//! The providers of oi-kit's list against the scripted server: one streamed turn with a tool call
//! for each wire family, with what each request carried, and what is read of their models. No
//! real provider is asked: `Config::reroute` sends every request to the fake server, with the
//! address it was meant for in `x-asked-for`.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, Call, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::providers::{self, Choice};
use claude_switch_agent::{Config, End, Event, Format, Prompt, Secret, Session, probe};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::Message;
use serde_json::{Value, json};

const KEY: &str = "sk-provider-key-0123456789";
/// A 1x1 PNG.
const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("cs-providers-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "alpha\n").unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn config(server: &FakeModel, id: &str, values: &[(&str, &str)], model: &str) -> Config {
    let values = values.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let mut c = Config::for_provider(Choice { id: id.into(), values }, Secret::new(KEY), model);
    c.reroute = Some(server.url.clone());
    c.system_prompt = "You are a test.".into();
    c.claude_home = None;
    c
}

fn open(config: Config) -> (Session, mpsc::Receiver<()>) {
    open_history(config, Conversation::empty())
}

fn open_history(config: Config, history: Conversation) -> (Session, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = std::sync::Mutex::new(tx);
    let wake = Arc::new(move || {
        let _ = tx.lock().unwrap().send(());
    });
    (Session::open("conversation-1", config, history, wake).unwrap(), rx)
}

fn until_idle(s: &Session, wake: &mpsc::Receiver<()>) -> Vec<Event> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut all = Vec::new();
    loop {
        all.extend(s.drain());
        if all.iter().any(|e| matches!(e, Event::Idle(_))) {
            return all;
        }
        assert!(Instant::now() < deadline && !s.is_asking(), "{all:?}");
        let _ = wake.recv_timeout(Duration::from_millis(50));
    }
}

/// "What is in a.txt?": the model reads the file, then answers. Gives the model requests.
fn turn(name: &str, server: &FakeModel, mut config: Config, usage: Option<(u64, u64)>) -> Vec<Recorded> {
    let folder = Folder::new(name);
    config.cwd = folder.0.clone();
    let (s, wake) = open(config);
    s.send("What is in a.txt?");
    let events = until_idle(&s, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{name}: {events:?}");
    let text: String = events
        .iter()
        .filter_map(|e| if let Event::Text { text, .. } = e { Some(text.as_str()) } else { None })
        .collect();
    assert!(text.ends_with("It says alpha."), "{name}: {text}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolResult { output, is_error: false, .. } if output.contains("alpha"))),
        "{name}: {events:?}"
    );
    let counted =
        events.iter().rev().find_map(|e| if let Event::Usage(u) = e { Some((u.input, u.output)) } else { None });
    assert_eq!(counted, usage, "{name}");
    let requests: Vec<Recorded> =
        server.model_requests().into_iter().filter(|r| !r.path.ends_with("/api/show")).collect();
    assert_eq!(requests.len(), 2, "{name}");
    assert!(String::from_utf8_lossy(&requests[1].body).contains("alpha"), "{name}: the result goes back");
    for r in server.requests() {
        assert!(r.header("model-gateway-session").is_none(), "{name}: the gateway's header went to a provider");
        assert!(!String::from_utf8_lossy(&r.body).contains(KEY), "{name}: the key is in a body");
        assert!(!r.path.contains(KEY), "{name}: the key is in an address");
    }
    requests
}

fn read() -> [Call<'static>; 1] {
    [Call("call_1", "Read", json!({"file_path": "a.txt"}))]
}

const USAGE: Tokens = Tokens { input: 50, output: 4, cache_read: 0, cache_write: 0 };

fn openai_replies() -> Vec<Reply> {
    vec![
        fake::openai_turn(&["Reading. "], &read(), Some(USAGE)),
        fake::openai_turn(&["It says ", "alpha."], &[], Some(USAGE)),
    ]
}

fn anthropic_replies() -> Vec<Reply> {
    vec![
        fake::anthropic_turn(&["Reading. "], &read(), USAGE),
        fake::anthropic_turn(&["It says ", "alpha."], &[], USAGE),
    ]
}

fn responses_replies() -> Vec<Reply> {
    vec![
        fake::responses_turn(&["Reading. "], &read(), USAGE),
        fake::responses_turn(&["It says ", "alpha."], &[], USAGE),
    ]
}

fn sse(chunks: Vec<Value>) -> Reply {
    Reply::Sse(chunks.into_iter().map(|c| (Duration::ZERO, format!("data: {c}\n\n"))).collect())
}

fn asked(r: &Recorded) -> &str {
    r.header("x-asked-for").expect("rerouted")
}

fn bearer() -> String {
    format!("Bearer {KEY}")
}

#[test]
fn an_openai_compatible_preset() {
    let server = FakeModel::start(openai_replies());
    let r = turn("groq", &server, config(&server, "groq", &[], "llama-3.3-70b-versatile"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://api.groq.com/openai/v1/chat/completions");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    let body = r[0].json();
    assert_eq!((&body["model"], &body["stream"]), (&json!("llama-3.3-70b-versatile"), &json!(true)));
    assert_eq!(body["messages"][0]["role"], "system");
    assert!(body.get("reasoning_effort").is_none(), "no level for a model that has none: {body}");
    assert!(body["max_tokens"].as_i64().unwrap() <= 32_000, "Groq's own name for it: {body}");
    assert!(body["tools"].as_array().unwrap().iter().any(|t| t["function"]["name"] == "Read"));
    assert!(r[1].json()["messages"].as_array().unwrap().iter().any(|m| m["role"] == "tool"));
}

#[test]
fn a_presets_own_headers_go_along_and_so_does_the_session_header_it_names() {
    let server = FakeModel::start(openai_replies());
    let r = turn("orca", &server, config(&server, "orcarouter", &[], "some/model"), Some((50, 4)));
    assert_eq!(r[0].header("x-title"), Some("goose"));
    let server = FakeModel::start(openai_replies());
    let r = turn("opencode", &server, config(&server, "opencode_go", &[], "glm-5"), Some((50, 4)));
    assert_eq!(r[1].header("x-opencode-session"), Some("conversation-1"));
}

#[test]
fn preserved_thinking_goes_back_to_the_provider() {
    let call = json!([{"index": 0, "id": "call_1", "type": "function",
        "function": {"name": "Read", "arguments": "{\"file_path\":\"a.txt\"}"}}]);
    let chunk = |delta: Value, finish: Value| json!({"id": "c", "model": "m", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    let first = sse(vec![
        chunk(json!({"role": "assistant", "reasoning_content": "I should look."}), Value::Null),
        chunk(json!({"tool_calls": call}), Value::Null),
        chunk(json!({}), json!("tool_calls")),
    ]);
    let server = FakeModel::start(vec![first, openai_replies().remove(1)]);
    let r = turn("deepseek", &server, config(&server, "custom_deepseek", &[], "deepseek-chat"), Some((50, 4)));
    assert!(r[1].json()["messages"].to_string().contains("\"reasoning_content\":\"I should look.\""), "{:?}", r[1]);
}

#[test]
fn a_definition_without_streaming_gets_whole_answers() {
    let answer = |message: Value| {
        Reply::status(
            200,
            json!({"id": "x", "model": "m", "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
                   "usage": {"prompt_tokens": 50, "completion_tokens": 4, "total_tokens": 54}}),
        )
    };
    let call = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
        "function": {"name": "Read", "arguments": "{\"file_path\":\"a.txt\"}"}}]});
    let server =
        FakeModel::start(vec![answer(call), answer(json!({"role": "assistant", "content": "It says alpha."}))]);
    let values = [("TANZU_AI_ENDPOINT", "https://tanzu.example/"), ("TANZU_AI_STREAMING", "false")];
    let r = turn("tanzu", &server, config(&server, "tanzu_ai", &values, "m"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://tanzu.example/openai/v1/chat/completions");
    assert_ne!(r[0].json()["stream"], true);
}

#[test]
fn an_anthropic_compatible_preset() {
    let server = FakeModel::start(anthropic_replies());
    let r = turn("minimax", &server, config(&server, "minimax", &[], "MiniMax-M2.5"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://api.minimax.io/anthropic/v1/messages");
    assert_eq!(r[0].header("x-api-key"), Some(KEY));
    assert!(r[0].header("authorization").is_none() && r[0].header("anthropic-version").is_some());
    let body = r[0].json();
    assert!(body["max_tokens"].as_i64().unwrap() >= 8_000, "{body}");
    assert!(body["system"].to_string().contains("cache_control"), "its cache goes by marks: {body}");
    assert!(body.get("output_config").is_none(), "the gateway's way to name an effort: {body}");
}

#[test]
fn openai_and_anthropic_themselves() {
    let server = FakeModel::start(responses_replies());
    let r = turn("openai", &server, config(&server, "openai", &[], "gpt-6.1-sol"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://api.openai.com/v1/responses");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    assert_eq!(r[0].json()["store"], json!(false));
    assert!(
        r[0].json().get("reasoning").and_then(|v| v.get("effort")).is_none(),
        "OpenAI default must not force an effort: {}",
        r[0].json()
    );

    let server = FakeModel::start(responses_replies());
    let mut explicit = config(&server, "openai", &[], "gpt-6.1-sol");
    explicit.effort = Some(claude_switch_agent::Effort::High);
    let r = turn("openai-explicit", &server, explicit, Some((50, 4)));
    assert_eq!((&r[0].json()["store"], &r[0].json()["reasoning"]["effort"]), (&json!(false), &json!("high")));

    let server = FakeModel::start(anthropic_replies());
    let r = turn("anthropic", &server, config(&server, "anthropic", &[], "claude-sonnet-5.5"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://api.anthropic.com/v1/messages");
    assert_eq!(r[0].header("x-api-key"), Some(KEY));
    assert_eq!(r[0].json()["max_tokens"], 32_000, "the catalogue's, at most what the gateway is asked for");
    // Default: thinking stays on and no effort is named.
    let body = r[0].json();
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert!(body.get("output_config").is_none(), "{body}");
}

#[test]
fn google() {
    let part = |part: Value| {
        json!({"candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP"}],
               "usageMetadata": {"promptTokenCount": 50, "candidatesTokenCount": 4, "totalTokenCount": 54},
               "modelVersion": "gemini"})
    };
    let server = FakeModel::start(vec![
        sse(vec![part(json!({"functionCall": {"name": "Read", "args": {"file_path": "a.txt"}}}))]),
        sse(vec![part(json!({"text": "It says "})), part(json!({"text": "alpha."}))]),
    ]);
    let r = turn("google", &server, config(&server, "google", &[], "gemini-2.5-pro"), Some((50, 4)));
    assert_eq!(
        asked(&r[0]),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
    );
    assert_eq!(r[0].header("x-goog-api-key"), Some(KEY));
    let body = r[0].json();
    assert!(body["systemInstruction"].to_string().contains("You are a test."), "{body}");
    assert!(body["tools"].to_string().contains("\"Read\"") && body["contents"].is_array(), "{body}");
    assert!(r[1].json()["contents"].to_string().contains("functionResponse"));
}

#[test]
fn azure_by_kind_of_endpoint_and_model() {
    let project = [("HOST", "https://res.services.ai.azure.com/api/projects/p")];
    for (model, path, header, replies) in [
        ("Phi-4", "/api/projects/p/openai/v1/chat/completions", "api-key", openai_replies()),
        ("gpt-5", "/api/projects/p/openai/v1/responses", "api-key", responses_replies()),
        ("claude-opus-4-6", "/anthropic/v1/messages", "x-api-key", anthropic_replies()),
    ] {
        let server = FakeModel::start(replies);
        let r = turn("azure", &server, config(&server, "azure_foundry", &project, model), Some((50, 4)));
        assert_eq!(asked(&r[0]), format!("https://res.services.ai.azure.com{path}"));
        assert_eq!(r[0].header(header), Some(KEY), "{model}");
        assert_eq!(r[0].json()["model"], model);
        assert_eq!(server.requests()[0].header("api-key"), Some(KEY), "the list of deployments is asked first");
    }
    let server = FakeModel::start(openai_replies());
    let alone = [("HOST", "https://mine.eastus.models.ai.azure.com")];
    let r = turn("azure-maas", &server, config(&server, "azure_foundry", &alone, "mine"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://mine.eastus.models.ai.azure.com/v1/chat/completions");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
}

#[test]
fn azure_sends_the_literal_deployment_name() {
    let server = FakeModel::start(responses_replies());
    server.set_page(
        "/api/projects/p/deployments",
        json!({"value": [{"type": "ModelDeployment", "name": "gpt-5-high", "modelName": "gpt-5",
            "modelPublisher": "OpenAI"}]}),
    );
    let host = [("HOST", "https://res.services.ai.azure.com/api/projects/p")];
    let r = turn("azure-literal", &server, config(&server, "azure_foundry", &host, "gpt-5-high"), Some((50, 4)));
    assert_eq!(r[0].json()["model"], "gpt-5-high");
    assert!(asked(&r[0]).ends_with("/openai/v1/responses"));
}

#[test]
fn databricks_and_its_gateway() {
    let server = FakeModel::start(openai_replies());
    let host = [("HOST", "https://dbc.cloud.databricks.com/")];
    let r = turn("databricks", &server, config(&server, "databricks", &host, "my-llama"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://dbc.cloud.databricks.com/serving-endpoints/my-llama/invocations");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    assert!(r[0].json().get("client_request_id").is_none());

    for (model, path, replies) in [
        ("databricks-claude-opus-4-7", "anthropic/v1/messages", anthropic_replies()),
        ("databricks-gpt-5-5", "openai/v1/responses", responses_replies()),
        ("databricks-llama", "mlflow/v1/chat/completions", openai_replies()),
    ] {
        let server = FakeModel::start(replies);
        let r = turn("databricks-v2", &server, config(&server, "databricks_v2", &host, model), Some((50, 4)));
        assert_eq!(asked(&r[0]), format!("https://dbc.cloud.databricks.com/ai-gateway/{path}"));
        assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    }
}

#[test]
fn snowflake_answers_whole_and_says_no_usage() {
    let delta = |d: Value| json!({"choices": [{"delta": d}]});
    let server = FakeModel::start(vec![
        sse(vec![
            delta(json!({"content_list": [{"type": "tool_use", "tool_use_id": "call_1", "name": "Read"}]})),
            delta(json!({"content_list": [{"type": "tool_use", "input": "{\"file_path\":\"a.txt\"}"}]})),
        ]),
        sse(vec![delta(json!({"content": "It says "})), delta(json!({"content": "alpha."}))]),
    ]);
    let values = [("HOST", "MyOrg-Account")];
    let r = turn("snowflake", &server, config(&server, "snowflake", &values, "claude-sonnet-4-5"), None);
    assert_eq!(asked(&r[0]), "https://myorg-account.snowflakecomputing.com/api/v2/cortex/inference:complete");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    assert_eq!(r[0].header("user-agent"), Some("claude-switch"));
    assert!(r[0].json()["tools"].to_string().contains("\"Read\""));
}

#[test]
fn ollama_is_asked_for_the_window_the_user_set_and_gets_no_key() {
    let mut replies = openai_replies();
    replies.insert(0, Reply::status(200, json!({"capabilities": ["tools"], "model_info": {}})));
    let server = FakeModel::start(replies);
    let mut c = config(&server, "ollama", &[], "qwen3");
    c.context_window = Some(32_768);
    let r = turn("ollama", &server, c, Some((50, 4)));
    assert_eq!(asked(&r[0]), "http://localhost:11434/v1/chat/completions");
    assert!(server.requests().iter().all(|r| !r.headers.values().any(|v| v.contains(KEY))));
    assert_eq!(r[0].json()["options"]["num_ctx"], 32_768, "{}", r[0].json());
}

#[test]
fn an_ollama_subagent_uses_its_own_context_window() {
    let show = || Reply::status(200, json!({"capabilities": ["tools"], "model_info": {}}));
    let task = Call("call_1", "Task", json!({"description": "Child", "prompt": "Reply", "model": "qwen3:8b"}));
    let server = FakeModel::start(vec![
        show(),
        fake::openai_turn(&[], &[task], Some(USAGE)),
        show(),
        fake::openai_turn(&["Child done."], &[], Some(USAGE)),
        fake::openai_turn(&["Done."], &[], Some(USAGE)),
    ]);
    let folder = Folder::new("ollama-child");
    let mut c = config(&server, "ollama", &[], "qwen3:32b");
    c.cwd = folder.0.clone();
    c.context_window = Some(32_768);
    c.subagent_models = vec!["qwen3:8b".into()];
    c.subagent_windows.insert("qwen3:8b".into(), 8_192);
    let (session, wake) = open(c);
    session.send("Ask a child.");
    let events = until_idle(&session, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    let requests: Vec<_> = server.model_requests().into_iter().filter(|r| !r.path.ends_with("/api/show")).collect();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].json()["options"]["num_ctx"], 32_768);
    assert_eq!(requests[1].json()["model"], "qwen3:8b");
    assert_eq!(requests[1].json()["options"]["num_ctx"], 8_192);
    assert_eq!(requests[2].json()["options"]["num_ctx"], 32_768);
}

#[test]
fn openrouter() {
    let server = FakeModel::start(openai_replies());
    let model = "anthropic/claude-sonnet-5.5";
    let r = turn("openrouter", &server, config(&server, "openrouter", &[], model), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://openrouter.ai/api/v1/chat/completions");
    assert_eq!(r[0].header("authorization"), Some(bearer().as_str()));
    let body = r[0].json();
    assert!(body.to_string().contains("cache_control"), "a Claude model's cache goes by marks: {body}");
    assert!(body.get("reasoning").and_then(|v| v.get("effort")).is_none(), "Default names no effort: {body}");
    assert!(body.get("user").is_none() && body.get("session_id").is_none(), "{body}");
}

#[test]
fn a_message_sent_meanwhile_goes_in_as_the_user_wrote_it() {
    let (gate_tx, gate_rx) = mpsc::channel();
    let mut replies = openai_replies();
    let last = replies.remove(1);
    let server = FakeModel::start(vec![Reply::Gate(gate_rx, Box::new(replies.remove(0))), last]);
    let folder = Folder::new("steer");
    let mut c = config(&server, "groq", &[], "m");
    c.cwd = folder.0.clone();
    let (s, wake) = open(c);
    s.send("Look");
    s.send("use tabs");
    gate_tx.send(()).unwrap();
    until_idle(&s, &wake);
    let messages = server.model_requests()[1].json()["messages"].as_array().unwrap().clone();
    // The user's words as they were, not wrapped; the date and branch note is the app's own.
    let sent = messages.iter().find(|m| m.to_string().contains("use tabs")).expect("the message went in");
    let words = sent["content"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| sent["content"][0]["text"].as_str().unwrap_or_default().to_owned());
    assert_eq!(words, "use tabs", "{sent}");
}

#[test]
fn a_refusal_that_repeats_the_key_is_shown_without_it() {
    for (id, model) in [("groq", "m"), ("minimax", "m"), ("google", "gemini-2.5-pro")] {
        let body = json!({"error": {"message": format!("Incorrect API key provided: {KEY}"), "type": "x"}});
        let server = FakeModel::start(vec![Reply::status(401, body)]);
        let (s, wake) = open(config(&server, id, &[], model));
        s.send("hi");
        let events = until_idle(&s, &wake);
        let text = format!("{events:?} {:?}", s.conversation());
        assert!(text.contains("<key>") && !text.contains(KEY), "{id}: {text}");
    }
}

#[test]
fn a_provider_needs_its_key_and_its_host() {
    let why = |c: Config| match Session::open("s", c, Conversation::empty(), Arc::new(|| {})) {
        Ok(_) => panic!("opened"),
        Err(e) => e.to_string(),
    };
    let choice = |id: &str| Choice { id: id.into(), values: Vec::new() };
    assert!(why(Config::for_provider(choice("groq"), Secret::new(""), "m")).contains("No API key is saved for Groq"));
    assert!(why(Config::for_provider(choice("databricks"), Secret::new("k"), "m")).contains("needs its Workspace URL"));
    assert!(why(Config::for_provider(choice("from-the-future"), Secret::new("k"), "m")).contains("does not know"));
}

// ---- models --------------------------------------------------------------------------------

fn ids(models: &[probe::Listed]) -> Vec<&str> {
    models.iter().map(|m| m.id.as_str()).collect()
}

#[test]
fn models_come_from_the_provider_else_from_the_definition() {
    // Live, with what the definition or the catalogue knows of each.
    let server = FakeModel::start(vec![]);
    server.set_models(
        200,
        json!({"data": [{"id": "openai/gpt-oss-120b"}, {"id": "whisper-large-v3"}, {"id": "new-one"}]}),
    );
    let models = probe::models(&config(&server, "groq", &[], "")).unwrap();
    assert!(!ids(&models).contains(&"whisper-large-v3"), "not a text model: {models:?}");
    let of = |id: &str| models.iter().find(|m| m.id == id).unwrap_or_else(|| panic!("{id}: {models:?}"));
    assert!(of("openai/gpt-oss-120b").window.is_some_and(|w| w > 100_000));
    assert_eq!(of("new-one").window, None, "nobody knows: not a made-up number");
    let request = &server.requests()[0];
    assert_eq!(asked(request), "https://api.groq.com/openai/v1/models");
    assert_eq!(request.header("authorization"), Some(bearer().as_str()));

    // No list there, or a refusal that is no list: the definition's.
    for status in [404, 400] {
        let server = FakeModel::start(vec![]);
        server.set_models(status, json!({"error": "no such thing"}));
        let read = probe::models_named_checked(&config(&server, "perplexity", &[], ""), &[]).unwrap();
        assert!(read.fallback, "{status} must report static catalogue fallback");
        assert!(ids(&read.models).iter().any(|id| id.starts_with("sonar")), "{status}: {:?}", read.models);
    }
    // A wrong key is said, not hidden behind the definition's list.
    let server = FakeModel::start(vec![]);
    server.set_models(401, json!({"error": {"message": format!("bad key {KEY}")}}));
    let why = probe::models(&config(&server, "mistral", &[], "")).unwrap_err();
    assert!(!why.contains(KEY) && why.to_lowercase().contains("authentication"), "{why}");
    // A definition that says its list is all there is: nothing is asked and it is not a fallback.
    let server = FakeModel::start(vec![]);
    let read = probe::models_named_checked(&config(&server, "fireworks-ai", &[], ""), &[]).unwrap();
    assert!(!read.fallback, "static-only provider is not a failed live fallback");
    let models = read.models;
    assert!(models.len() >= 5 && server.requests().is_empty());
    assert!(models.iter().all(|m| m.window.is_some()), "{models:?}");
}

#[test]
fn own_servers_say_their_models_and_windows() {
    let server = FakeModel::start(vec![]);
    server.set_models(200, json!({"data": [{"id": "local-model", "meta": {"n_ctx": 16384}}]}));
    let values = [("LMSTUDIO_HOST", "http://127.0.0.1:1234/v1/")];
    let models = probe::models(&config(&server, "lmstudio", &values, "")).unwrap();
    assert_eq!(models[0].window, Some(16_384));
    assert_eq!(asked(&server.requests()[0]), "http://127.0.0.1:1234/v1/models", "no second /v1");

    let server = FakeModel::start(vec![]);
    server.set_page("/api/tags", json!({"models": [{"name": "qwen3:8b"}]}));
    let models = probe::models(&config(&server, "ollama", &[("HOST", "nas")], "")).unwrap();
    assert_eq!((ids(&models), models[0].window), (vec!["qwen3:8b"], None));
    assert_eq!(asked(&server.requests()[0]), "http://nas:11434/api/tags");
}

#[test]
fn named_models_get_the_detail_budget_before_other_models() {
    let server = FakeModel::start(vec![]);
    let entry = |id: String| json!({"id": id, "context_length": 128_000, "supported_parameters": ["tools"]});
    let data: Vec<_> =
        (0..70).map(|i| entry(format!("a/model-{i:02}"))).chain([entry("z/selected".to_owned())]).collect();
    server.set_models(200, json!({"data": data}));
    let models = probe::models_named(&config(&server, "openrouter", &[], ""), &["z/selected".into()]).unwrap();
    assert_eq!(models[0].id, "z/selected");
    assert_eq!(models[0].window, Some(128_000));
    assert!(models[0].live_window);
    assert!(!models[64].live_window);
}

#[test]
fn a_single_inventory_response_preserves_the_local_servers_smaller_window() {
    let server = FakeModel::start(vec![]);
    server.set_models_once(json!({"data": [{"id": "local-model", "meta": {"n_ctx": 8192}}]}));
    let models = probe::models(&config(&server, "lmstudio", &[], "")).unwrap();
    assert_eq!(models[0].window, Some(8_192));
    assert!(models[0].live_window);
    assert_eq!(server.requests().len(), 1);
}

#[test]
fn the_local_servers_exact_128000_context_is_known() {
    let server = FakeModel::start(vec![]);
    server.set_models(200, json!({"data": [{"id": "local-model", "meta": {"n_ctx": 128000}}]}));
    let models = probe::models(&config(&server, "lmstudio", &[], "")).unwrap();
    assert_eq!(models[0].window, Some(128_000));
    assert!(models[0].live_window);
}

#[test]
fn short_keys_replace_the_whole_error_detail() {
    let server = FakeModel::start(vec![]);
    server.set_models(401, json!({"error": {"message": "opaque fixture"}}));
    let mut c = config(&server, "mistral", &[], "");
    c.api_key = Secret::new("abc");
    let error = probe::models(&c).unwrap_err();
    assert_eq!(error, "The endpoint returned an error.");
}

#[test]
fn a_custom_endpoint_cannot_redirect_a_key_to_another_origin() {
    let other = FakeModel::start(vec![]);
    let destination = format!("{}/v1/chat/completions", other.url);
    let server = FakeModel::start(vec![Reply::status_with(307, &[("location", &destination)], json!({}))]);
    let c = Config::new(Format::OpenAi, &server.url, Secret::new(KEY), "fixture");
    assert!(probe::test(&c).is_err());
    assert!(other.requests().is_empty());
}

/// #175's Responses transport makes its own connection, and follows the rule of every other
/// client: a 307 or a 308 to another origin would carry the whole request, the conversation in
/// it, wherever it points, so nothing is delivered there. One inside the same origin is
/// followed. With the session's request guard set, none is followed, and a request that ended
/// before any answer is not sent again on the transport's own: every request that reached the
/// server was one the guard allowed. (The transport's own new tries of a failed request are
/// made elsewhere, each after the guard said so.)
#[test]
fn a_responses_transport_follows_no_redirect_away_and_none_unasked() {
    use claude_switch_agent::RequestGuard;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let ok = || fake::responses_turn(&["OK"], &[], Tokens::default());
    let same = "/v1/responses/moved";
    for status in [307, 308] {
        let other = FakeModel::start(vec![]);
        let destination = format!("{}/v1/responses", other.url);
        let server = FakeModel::start(vec![Reply::status_with(status, &[("location", &destination)], json!({}))]);
        let c = Config::new(Format::Responses, &server.url, Secret::new(KEY), "fixture");
        assert!(probe::test(&c).is_err(), "{status} is not an answer");
        assert!(!server.model_requests().is_empty());
        assert!(other.requests().is_empty(), "{status}: the request reached another origin");
    }
    // Inside the same origin: followed, as by every other client.
    let server = FakeModel::start(vec![Reply::status_with(307, &[("location", same)], json!({})), ok()]);
    let c = Config::new(Format::Responses, &server.url, Secret::new(KEY), "fixture");
    assert_eq!(probe::test(&c).unwrap(), "OK");
    let paths: Vec<_> = server.model_requests().iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, ["/v1/responses", same]);

    // With the session's request guard set: no redirect is followed, even inside the origin. (A
    // new try of the failed request is the transport's own, made after the guard said so.)
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let server = FakeModel::start(vec![Reply::status_with(307, &[("location", same)], json!({})), ok(), ok(), ok()]);
    let mut c = Config::new(Format::Responses, &server.url, Secret::new(KEY), "fixture");
    c.request_guard = Some(RequestGuard(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })));
    let _ = probe::test(&c);
    let sent = server.model_requests().len();
    assert!(sent >= 1);
    assert!(server.model_requests().iter().all(|r| r.path == "/v1/responses"), "the redirected request was made");

    // A request that ended before any answer is not sent again on the transport's own, unseen by
    // the guard: every request that reached the server was one the guard allowed.
    let asked = Arc::new(AtomicUsize::new(0));
    let count = asked.clone();
    let server = FakeModel::start(vec![Reply::Close, ok(), ok(), ok()]);
    let mut c = Config::new(Format::Responses, &server.url, Secret::new(KEY), "fixture");
    c.request_guard = Some(RequestGuard(Arc::new(move || {
        count.fetch_add(1, Ordering::SeqCst);
        Ok(())
    })));
    let _ = probe::test(&c);
    let sent = server.model_requests().len();
    assert!(sent >= 1);
    assert_eq!(sent, asked.load(Ordering::SeqCst), "every request sent was asked first: {sent} sent");
}

#[test]
fn listed_deployments_use_the_underlying_models_window() {
    let server = FakeModel::start(vec![]);
    server.set_page(
        "/api/projects/p/deployments",
        json!({"value": [{"type": "ModelDeployment", "name": "production-chat", "modelName": "gpt-5",
            "modelPublisher": "OpenAI"}]}),
    );
    let host = [("HOST", "https://res.services.ai.azure.com/api/projects/p")];
    let models = probe::models(&config(&server, "azure_foundry", &host, "")).unwrap();
    assert_eq!(ids(&models), ["production-chat"]);
    assert_eq!(models[0].window, Some(400_000));

    let server = FakeModel::start(vec![]);
    let deployment = json!({"name": "production-chat", "config": {"served_entities": [{
        "entity_name": "system.ai.databricks-gpt-5-4"
    }]}});
    server.set_page("/api/2.0/serving-endpoints", json!({"endpoints": [deployment.clone()]}));
    server.set_page("/api/2.0/serving-endpoints/production-chat", deployment);
    let host = [("HOST", "https://dbc.cloud.databricks.com")];
    let models = probe::models(&config(&server, "databricks", &host, "")).unwrap();
    let underlying = providers::listed("databricks", "system.ai.databricks-gpt-5-4");
    assert!(underlying.window.is_some());
    assert_eq!(ids(&models), ["production-chat"]);
    assert_eq!(models[0].window, underlying.window);
}

#[test]
fn openrouters_best_known_models_come_first_and_only_those_that_call_tools() {
    let model = |id: &str, tools: bool| {
        let parameters = if tools { json!(["tools"]) } else { json!([]) };
        json!({"id": id, "context_length": 77_000, "supported_parameters": parameters})
    };
    let server = FakeModel::start(vec![]);
    server.set_models(
        200,
        json!({"data": [model("aaa/unknown", true), model("zzz/no-tools", false), model("anthropic/claude-opus-5.5", true)]}),
    );
    let models = probe::models(&config(&server, "openrouter", &[], "")).unwrap();
    assert_eq!(ids(&models), ["anthropic/claude-opus-5.5", "aaa/unknown"]);
    assert_eq!(models[0].efforts, ["low", "medium", "high", "max"]);
    assert_eq!(models[1].window, Some(77_000), "its own number for one the catalogue lacks");
}

#[test]
fn openrouter_uses_the_live_variant_window_before_the_base_catalogue() {
    let server = FakeModel::start(vec![]);
    let variant = "deepseek/deepseek-v4-flash:nitro";
    server.set_models(
        200,
        json!({"data": [{
            "id": variant, "context_length": 64_000, "supported_parameters": ["tools"]
        }]}),
    );
    let models = probe::models(&config(&server, "openrouter", &[], "")).unwrap();
    assert_eq!(ids(&models), [variant]);
    assert_eq!(models[0].window, Some(64_000));
}

#[test]
fn what_is_known_of_a_model() {
    let usage = claude_switch_agent::Usage { input: 1_000_000, output: 100_000, ..Default::default() };
    assert!(probe::estimate_cost("google", "gemini-2.5-pro", &usage).is_some_and(|c| c > 0.0));
    assert_eq!(probe::estimate_cost("lmstudio", "claude-sonnet-4-5", &usage), None, "one's own server is free");
    assert_eq!(probe::takes_pictures("google", "gemini-2.5-pro"), Some(true));
    assert_eq!(probe::takes_pictures("amazeeai", "chat"), Some(true), "the definition says so");
    assert_eq!(probe::takes_pictures("snowflake", "claude-sonnet-4-5"), Some(false), "its format has none");
    assert_eq!(probe::takes_pictures("lmstudio", "no-such-model"), None);
}

// ---- pictures ------------------------------------------------------------------------------

/// The body of the one request a prompt with a picture makes.
fn with_picture(mut config: Config, server: &FakeModel) -> String {
    config.reroute = config.provider.is_some().then(|| server.url.clone());
    config.system_prompt = "You are a test.".into();
    config.claude_home = None;
    let (s, wake) = open(config);
    s.send(Prompt { text: "What is this?".into(), pictures: vec![("image/png".into(), PNG.into())] });
    until_idle(&s, &wake);
    String::from_utf8(server.model_requests().pop().expect("a request").body).unwrap()
}

#[test]
fn a_picture_goes_out_in_every_format() {
    let own = |format, reply, model: &str| {
        let server = FakeModel::start(vec![reply]);
        with_picture(Config::new(format, &server.url, Secret::new(KEY), model), &server)
    };
    let chat = || fake::openai_turn(&["A dot."], &[], None);
    let responses = || fake::responses_turn(&["A dot."], &[], USAGE);
    // A model the catalogue knows, and a gateway's own name that it does not.
    for model in ["gpt-6.1-sol", "gateway-only-name"] {
        let body = own(Format::OpenAi, chat(), model);
        assert!(body.contains(&format!("data:image/png;base64,{PNG}")) && !body.contains("omitted"), "{body}");
        let body = own(Format::Responses, responses(), model);
        assert!(body.contains("input_image") && body.contains(PNG) && !body.contains("omitted"), "{body}");
    }
    let body = own(Format::Anthropic, fake::anthropic_turn(&["A dot."], &[], USAGE), "sonnet[1m]");
    assert!(body.contains(PNG) && body.contains("\"media_type\":\"image/png\""), "{body}");

    let server =
        FakeModel::start(vec![sse(vec![json!({"candidates": [{"content": {"parts": [{"text": "A dot."}]}}]})])]);
    let body = with_picture(config(&server, "google", &[], "gemini-2.5-pro"), &server);
    assert!(body.contains(PNG) && body.contains("image/png"), "{body}");
}

#[test]
#[cfg(unix)]
fn picture_paths_stay_text_across_steps() {
    use base64::Engine;

    for provider in [None, Some("databricks")] {
        let server = FakeModel::start(openai_replies());
        let mut config = match provider {
            Some(id) => config(&server, id, &[("HOST", "https://dbc.cloud.databricks.com")], "my-llama"),
            None => Config::new(Format::OpenAi, &server.url, Secret::new(KEY), "gateway-only-name"),
        };
        let folder = Folder::new(provider.unwrap_or("custom-picture-path"));
        let path = folder.0.join("not-attached.png");
        std::fs::write(&path, base64::engine::general_purpose::STANDARD.decode(PNG).unwrap()).unwrap();
        config.cwd = folder.0.clone();
        config.claude_home = None;
        let (session, wake) = open(config);
        let text = format!("The path {} is just text.", path.display());
        session.send(Prompt { text: text.clone(), pictures: vec![("image/png".into(), PNG.into())] });
        let events = until_idle(&session, &wake);
        assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
        let requests = server.model_requests();
        assert_eq!(requests.len(), 2);
        let user = |request: &Recorded| {
            let body = request.json();
            body["messages"].as_array().unwrap().iter().find(|m| m["role"] == "user").unwrap().clone()
        };
        let first = user(&requests[0]);
        assert_eq!(first, user(&requests[1]));
        assert!(first.to_string().contains(&text));
        let pictures = usize::from(provider.is_none());
        assert_eq!(first.to_string().matches(PNG).count(), pictures, "only the explicit image may travel");
        if provider.is_some() {
            assert!(first.to_string().contains("image omitted"), "an unknown preset model gets no image");
        }
    }
}

#[test]
fn replaying_a_picture_to_a_text_only_anthropic_preset_replaces_it_with_text() {
    let server = FakeModel::start(vec![fake::anthropic_turn(&["OK"], &[], USAGE)]);
    let config = config(&server, "minimax", &[], "MiniMax-M2.5");
    assert_eq!(probe::takes_pictures("minimax", &config.model), Some(false));
    let history = Conversation::new_unvalidated([
        Message::user().with_text("What is this?").with_image(PNG.to_owned(), "image/png".to_owned()),
        Message::assistant().with_text("A dot."),
    ]);
    let (session, wake) = open_history(config, history);
    session.send("Continue.");
    let events = until_idle(&session, &wake);
    assert!(matches!(events.last(), Some(Event::Idle(End::Done))));
    let body = server.model_requests()[0].json().to_string();
    assert!(!body.contains(PNG) && body.contains("image omitted"));
}

#[test]
fn a_model_that_takes_none_is_told_so() {
    let server = FakeModel::start(vec![fake::openai_turn(&["?"], &[], None)]);
    let body = with_picture(config(&server, "groq", &[], "llama-3.3-70b-versatile"), &server);
    assert!(!body.contains(PNG) && body.contains("image omitted"), "{body}");
    let server = FakeModel::start(vec![sse(vec![json!({"choices": [{"delta": {"content": "?"}}]})])]);
    let body = with_picture(config(&server, "snowflake", &[("HOST", "a")], "claude-sonnet-4-5"), &server);
    assert!(!body.contains(PNG) && body.contains("image omitted"), "{body}");
}

// ---- the list ------------------------------------------------------------------------------

#[test]
fn every_definition_of_oi_kit_is_in_the_list_once() {
    let all = providers::all();
    let mut kit: Vec<String> = oi_kit_providers::declarative::fixed_provider_configs()
        .unwrap()
        .into_iter()
        .map(|d| d.name)
        .chain(
            [
                "openai",
                "anthropic",
                "google",
                "openrouter",
                "ollama",
                "azure_foundry",
                "databricks",
                "databricks_v2",
                "snowflake",
            ]
            .map(str::to_owned),
        )
        .collect();
    let mut ids: Vec<String> = all.iter().map(|p| p.id.clone()).collect();
    kit.sort();
    ids.sort();
    assert_eq!(ids, kit, "the list and oi-kit's definitions differ");
    let mut names: Vec<String> = all.iter().map(|p| p.name.to_lowercase()).collect();
    names.dedup();
    assert_eq!(names.len(), all.len(), "two providers of one name");
    for p in all {
        assert!(p.fields.len() <= 5 && p.headers.len() <= 5, "{}: more rows than Settings has ids for", p.id);
        assert!(p.page.as_deref().is_none_or(|u| url::Url::parse(u).is_ok()), "{}: {:?}", p.id, p.page);
    }
}

#[test]
fn routstr_adds_only_one_version_segment() {
    let server = FakeModel::start(openai_replies());
    let host = [("ROUTSTR_HOST", "https://routstr.example/v1/")];
    let r = turn("routstr", &server, config(&server, "routstr", &host, "gateway-only-name"), Some((50, 4)));
    assert_eq!(asked(&r[0]), "https://routstr.example/v1/chat/completions");
}

#[test]
fn an_address_holds_nothing_odd() {
    let at = |id: &str, field: &str, value: &str| {
        providers::find(id).unwrap().address(&[(field.to_owned(), value.to_owned())])
    };
    assert_eq!(at("databricks", "HOST", "dbc.example").unwrap(), "https://dbc.example");
    assert_eq!(
        at("snowflake", "HOST", "https://A.snowflakecomputing.com/").unwrap(),
        "https://a.snowflakecomputing.com"
    );
    assert_eq!(
        at("moonshot", "MOONSHOT_BASE_URL", " https://api.moonshot.ai/v1 ").unwrap(),
        "https://api.moonshot.ai/v1"
    );
    for (id, field, bad) in [
        ("databricks", "HOST", "http://dbc.example"),
        ("azure_foundry", "HOST", "http://res.services.ai.azure.com"),
        ("snowflake", "HOST", "http://account"),
        ("ollama", "HOST", "http://user:pass@nas"),
        ("ollama", "HOST", "file:///etc"),
        ("moonshot", "MOONSHOT_BASE_URL", "ftp://x"),
        ("databricks", "HOST", " "),
    ] {
        assert!(at(id, field, bad).is_err(), "{id} took {bad}");
    }
    assert_eq!(providers::origin("https://api.groq.com/openai/v1").as_deref(), Some("https://api.groq.com"));
}

/// #172's request guard is asked before every request a session sends, on a provider of the list
/// as on an endpoint of the user's own, whichever client the provider has. A refused one is never
/// sent, and every one sent was asked first.
#[test]
fn the_request_guard_is_asked_before_every_request_whatever_the_client() {
    use claude_switch_agent::RequestGuard;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let gemini = || {
        let part = |part: Value| {
            json!({"candidates": [{"content": {"role": "model", "parts": [part]}, "finishReason": "STOP"}],
                   "usageMetadata": {"promptTokenCount": 50, "candidatesTokenCount": 4, "totalTokenCount": 54},
                   "modelVersion": "gemini"})
        };
        vec![
            sse(vec![part(json!({"functionCall": {"name": "Read", "args": {"file_path": "a.txt"}}}))]),
            sse(vec![part(json!({"text": "It says "})), part(json!({"text": "alpha."}))]),
        ]
    };
    let cortex = || {
        let delta = |d: Value| json!({"choices": [{"delta": d}]});
        vec![
            sse(vec![
                delta(json!({"content_list": [{"type": "tool_use", "tool_use_id": "call_1", "name": "Read"}]})),
                delta(json!({"content_list": [{"type": "tool_use", "input": "{\"file_path\":\"a.txt\"}"}]})),
            ]),
            sse(vec![delta(json!({"content": "It says "})), delta(json!({"content": "alpha."}))]),
        ]
    };
    let whole = || {
        let answer = |message: Value| {
            Reply::status(
                200,
                json!({"id": "x", "model": "m", "choices": [{"index": 0, "message": message, "finish_reason": "stop"}],
                       "usage": {"prompt_tokens": 50, "completion_tokens": 4, "total_tokens": 54}}),
            )
        };
        let call = json!({"role": "assistant", "content": null, "tool_calls": [{"id": "call_1", "type": "function",
            "function": {"name": "Read", "arguments": "{\"file_path\":\"a.txt\"}"}}]});
        vec![answer(call), answer(json!({"role": "assistant", "content": "It says alpha."}))]
    };
    let project = [("HOST", "https://res.services.ai.azure.com/api/projects/p")];
    let databricks = [("HOST", "https://dbc.cloud.databricks.com/")];
    let account = [("HOST", "MyOrg-Account")];
    let tanzu = [("TANZU_AI_ENDPOINT", "https://tanzu.example/"), ("TANZU_AI_STREAMING", "false")];
    // Each kind of client: a definition's for either engine, oi-kit's own builders, the ones that
    // make their connection themselves, and the one that takes a decorator.
    struct Case<'a> {
        id: &'a str,
        values: &'a [(&'a str, &'a str)],
        model: &'a str,
        replies: &'a dyn Fn() -> Vec<Reply>,
    }
    let cases = [
        Case { id: "groq", values: &[], model: "llama-3.3-70b-versatile", replies: &openai_replies },
        Case { id: "custom_deepseek", values: &[], model: "deepseek-chat", replies: &openai_replies },
        Case { id: "openai", values: &[], model: "gpt-6.1-sol", replies: &responses_replies },
        Case { id: "anthropic", values: &[], model: "claude-sonnet-5.5", replies: &anthropic_replies },
        Case { id: "minimax", values: &[], model: "MiniMax-M2.5", replies: &anthropic_replies },
        Case { id: "openrouter", values: &[], model: "anthropic/claude-sonnet-5.5", replies: &openai_replies },
        Case { id: "google", values: &[], model: "gemini-2.5-pro", replies: &gemini },
        Case { id: "azure_foundry", values: &project, model: "Phi-4", replies: &openai_replies },
        Case { id: "databricks", values: &databricks, model: "my-llama", replies: &openai_replies },
        Case {
            id: "databricks_v2",
            values: &databricks,
            model: "databricks-claude-opus-4-7",
            replies: &anthropic_replies,
        },
        Case { id: "snowflake", values: &account, model: "claude-sonnet-4-5", replies: &cortex },
        Case { id: "tanzu_ai", values: &tanzu, model: "m", replies: &whole },
    ];
    let own: Vec<(Format, &dyn Fn() -> Vec<Reply>)> = vec![
        (Format::Anthropic, &anthropic_replies),
        (Format::OpenAi, &openai_replies),
        (Format::Responses, &responses_replies),
    ];
    let folder = Folder::new("guard");
    let refusing = || RequestGuard(Arc::new(|| Err(anyhow::Error::msg("the trial's budget is spent"))));

    // Refused: nothing reaches the server, not a list of models, and the turn says why. Allowed:
    // every request sent was asked first.
    for Case { id, values, model, replies } in &cases {
        let refused = FakeModel::start(replies());
        let mut c = config(&refused, id, values, model);
        c.request_guard = Some(refusing());
        c.cwd = folder.0.clone();
        let (session, wake) = open(c);
        session.send("What is in a.txt?");
        let events = until_idle(&session, &wake);
        assert!(
            matches!(events.last(), Some(Event::Idle(End::Failed { message, .. })) if message.contains("budget is spent")),
            "{id}: {events:?}"
        );
        assert!(refused.requests().is_empty(), "{id}: a refused request was sent");

        let allowed = FakeModel::start(replies());
        let asked = Arc::new(AtomicUsize::new(0));
        let count = asked.clone();
        let mut c = config(&allowed, id, values, model);
        c.request_guard = Some(RequestGuard(Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })));
        c.cwd = folder.0.clone();
        let (session, wake) = open(c);
        session.send("What is in a.txt?");
        let events = until_idle(&session, &wake);
        assert!(matches!(events.last(), Some(Event::Idle(End::Done))), "{id}: {events:?}");
        let sent = allowed.model_requests().len();
        let times = asked.load(Ordering::SeqCst);
        assert!(sent >= 2 && times >= sent, "{id}: {sent} sent, {times} asked");
    }
    // The user's own endpoints, in each format.
    for (format, replies) in &own {
        let refused = FakeModel::start(replies());
        let mut c = Config::new(*format, &refused.url, Secret::new(KEY), "sonnet");
        c.request_guard = Some(refusing());
        c.cwd = folder.0.clone();
        let (session, wake) = open(c);
        session.send("What is in a.txt?");
        let events = until_idle(&session, &wake);
        assert!(
            matches!(events.last(), Some(Event::Idle(End::Failed { .. }))) && refused.requests().is_empty(),
            "{format:?}: {events:?}"
        );
    }
}
