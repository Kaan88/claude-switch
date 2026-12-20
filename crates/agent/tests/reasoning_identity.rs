//! Signed and encrypted reasoning stays with the connection that produced it. A connection is
//! known by an opaque identity of its provider, its endpoint's name and the address it resolved
//! to, never by its key. Two connections with one address but two names are two connections, and
//! one provider saved for two addresses is two. So switching from A to B sends B nothing of A's
//! reasoning, and coming back to A replays A's own again. A session saved under an older name
//! goes on without that reasoning.
//!
//! No real provider is asked: a provider of the list is rerouted to the scripted server
//! (`Config::reroute`), and an endpoint of the user's own is the scripted server itself.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use claude_switch_agent::fake::{self, FakeModel, Recorded, Reply, Tokens};
use claude_switch_agent::providers::Choice;
use claude_switch_agent::{Config, End, Event, Format, Prompt, Secret, Session};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_provider_types::conversation::message::{InferenceMetadata, Message, MessageContent};
use serde_json::{Value, json};

const KEY: &str = "sk-reasoning-key-0123456789";

/// The wire a provider speaks, and what its reasoning looks like in a request.
#[derive(Clone, Copy, PartialEq)]
enum Wire {
    Responses,
    Anthropic,
}

impl Wire {
    /// An answer with reasoning under `mark` (`None`: a plain one). `n` keeps its ids its own.
    fn reply(self, mark: Option<&str>, n: usize) -> Reply {
        match self {
            Wire::Responses => {
                let Reply::Sse(chunks) = fake::responses_turn(&["Done."], &[], Tokens::default()) else {
                    unreachable!()
                };
                let mut body = String::new();
                for (_, chunk) in chunks {
                    let chunk = chunk.replace("msg_1", &format!("msg_{n}"));
                    body.push_str(&chunk);
                    if let Some(mark) = mark
                        && chunk.contains("response.created")
                    {
                        body.push_str("data: ");
                        body.push_str(
                            &json!({"type":"response.output_item.done", "sequence_number":2, "output_index":0,
                                "item":{"type":"reasoning","id":format!("rs_{n}"),
                                    "summary":[{"type":"summary_text","text":format!("summary-{mark}")}],
                                    "encrypted_content":format!("opaque-{mark}")}})
                            .to_string(),
                        );
                        body.push_str("\n\n");
                    }
                }
                Reply::Status { status: 200, headers: Vec::new(), body }
            }
            Wire::Anthropic => {
                let ev = |name: &str, data: Value| (Duration::ZERO, format!("event: {name}\ndata: {data}\n\n"));
                let mut out = vec![ev(
                    "message_start",
                    json!({"type": "message_start", "message": {"id": format!("msg_{n}"), "type": "message",
                        "role": "assistant", "model": "fake", "content": [], "stop_reason": null,
                        "usage": {"input_tokens": 1, "output_tokens": 1, "cache_read_input_tokens": 0,
                                  "cache_creation_input_tokens": 0}}}),
                )];
                let mut index = 0;
                if let Some(mark) = mark {
                    out.push(ev(
                        "content_block_start",
                        json!({"type": "content_block_start", "index": 0,
                        "content_block": {"type": "thinking", "thinking": ""}}),
                    ));
                    out.push(ev(
                        "content_block_delta",
                        json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "thinking_delta", "thinking": format!("Thinking about {mark}.")}}),
                    ));
                    out.push(ev(
                        "content_block_delta",
                        json!({"type": "content_block_delta", "index": 0,
                        "delta": {"type": "signature_delta", "signature": format!("sig-{mark}")}}),
                    ));
                    out.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": 0})));
                    index = 1;
                }
                out.push(ev(
                    "content_block_start",
                    json!({"type": "content_block_start", "index": index,
                    "content_block": {"type": "text", "text": ""}}),
                ));
                out.push(ev(
                    "content_block_delta",
                    json!({"type": "content_block_delta", "index": index,
                    "delta": {"type": "text_delta", "text": "Done."}}),
                ));
                out.push(ev("content_block_stop", json!({"type": "content_block_stop", "index": index})));
                out.push(ev(
                    "message_delta",
                    json!({"type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": null}, "usage": {"output_tokens": 4}}),
                ));
                out.push(ev("message_stop", json!({"type": "message_stop"})));
                Reply::Sse(out)
            }
        }
    }

    /// Whether `request` carries the reasoning made under `mark`.
    fn carries(self, request: &Recorded, mark: &str) -> bool {
        match self {
            Wire::Responses => request.json()["input"].to_string().contains(&format!("opaque-{mark}")),
            Wire::Anthropic => request.json()["messages"].to_string().contains(&format!("sig-{mark}")),
        }
    }
}

struct Folder(PathBuf);

impl Folder {
    fn new() -> Folder {
        let dir = std::env::temp_dir().join(format!("cs-reasoning-identity-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Folder(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wake() -> (Arc<dyn Fn() + Send + Sync>, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel();
    let tx = Mutex::new(tx);
    (
        Arc::new(move || {
            let _ = tx.lock().unwrap().send(());
        }),
        rx,
    )
}

fn send_turn(session: &Session, rx: &mpsc::Receiver<()>, prompt: &str) {
    session.send(Prompt { text: prompt.into(), pictures: Vec::new() });
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut events = Vec::new();
    while !events.iter().any(|e| matches!(e, Event::Idle(_))) {
        assert!(Instant::now() < deadline, "{prompt}: {events:?}");
        let _ = rx.recv_timeout(Duration::from_millis(20));
        events.extend(session.drain());
    }
    assert!(events.iter().any(|e| matches!(e, Event::Idle(End::Done))), "{prompt}: {events:?}");
}

fn ready(c: &mut Config, folder: &Folder) {
    c.cwd = folder.0.clone();
    c.system_prompt = "You are a test.".into();
    c.claude_home = None;
}

/// An endpoint of the user's own: the scripted server itself.
fn own(format: Format, server: &FakeModel, folder: &Folder, name: Option<&str>) -> Config {
    let mut c = Config::new(format, format!("{}/v1", server.url), Secret::new(KEY), "fixture-model");
    ready(&mut c, folder);
    c.endpoint_name = name.map(str::to_owned);
    c
}

/// A provider of the list, asked at the scripted server whatever address it resolved to.
fn listed(
    id: &str,
    values: &[(&str, &str)],
    model: &str,
    server: &FakeModel,
    folder: &Folder,
    name: Option<&str>,
) -> Config {
    let values = values.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect();
    let mut c = Config::for_provider(Choice { id: id.into(), values }, Secret::new(KEY), model);
    c.reroute = Some(server.url.clone());
    ready(&mut c, folder);
    c.endpoint_name = name.map(str::to_owned);
    c
}

/// Two connections, A and B, of one wire: A's requests and B's once three turns were made (A, B, A).
struct Pair {
    a: Config,
    b: Config,
    wire: Wire,
    requests: Box<dyn Fn() -> (Vec<Recorded>, Vec<Recorded>)>,
}

/// One server answers both: the same address for both connections, or a provider rerouted to it.
fn one_server(wire: Wire, configs: impl FnOnce(&FakeModel) -> (Config, Config)) -> Pair {
    let server = Arc::new(FakeModel::start(vec![wire.reply(Some("a"), 1), wire.reply(None, 2), wire.reply(None, 3)]));
    let (a, b) = configs(&server);
    let requests = move || {
        let all = server.model_requests();
        assert_eq!(all.len(), 3, "A, B and A again: {} requests", all.len());
        (vec![all[0].clone(), all[2].clone()], vec![all[1].clone()])
    };
    Pair { a, b, wire, requests: Box::new(requests) }
}

/// A server of its own for each connection.
fn two_servers(wire: Wire, configs: impl FnOnce(&FakeModel, &FakeModel) -> (Config, Config)) -> Pair {
    let first = Arc::new(FakeModel::start(vec![wire.reply(Some("a"), 1), wire.reply(None, 3)]));
    let second = Arc::new(FakeModel::start(vec![wire.reply(None, 2)]));
    let (a, b) = configs(&first, &second);
    let requests = move || (first.model_requests(), second.model_requests());
    Pair { a, b, wire, requests: Box::new(requests) }
}

fn across(pair: Pair, case: &str) {
    let folder = Folder::new();
    let file = folder.0.join("identity.jsonl");
    let (wake, rx) = wake();
    let session = Session::open_file("identity", pair.a.clone(), &file, wake.clone()).unwrap();
    send_turn(&session, &rx, "Begin on A.");
    let session = session.reopen_file(pair.b, wake.clone(), None).unwrap();
    send_turn(&session, &rx, "Now on B.");
    let session = session.reopen_file(pair.a, wake.clone(), None).unwrap();
    send_turn(&session, &rx, "Back on A.");
    let (a, b) = (pair.requests)();
    assert_eq!((a.len(), b.len()), (2, 1), "{case}");
    assert!(!pair.wire.carries(&a[0], "a"), "{case}: nothing to carry on the first turn");
    assert!(!pair.wire.carries(&b[0], "a"), "{case}: B's request carries A's reasoning: {}", pair.wire.request(&b[0]));
    assert!(
        pair.wire.carries(&a[1], "a"),
        "{case}: back on A, its own reasoning is not replayed: {}",
        pair.wire.request(&a[1])
    );
}

impl Wire {
    fn request(self, request: &Recorded) -> String {
        let body = request.json();
        match self {
            Wire::Responses => body["input"].to_string(),
            Wire::Anthropic => body["messages"].to_string(),
        }
    }
}

#[test]
fn reasoning_stays_with_the_connection_however_two_are_told_apart() {
    let project = [("HOST", "https://res.services.ai.azure.com/api/projects/p")];
    let cases: Vec<(&str, Pair)> = vec![
        // An endpoint of the user's own, in the Responses format.
        ("own Responses: one address, two names", {
            let folder = Folder::new();
            one_server(Wire::Responses, |server| {
                (
                    own(Format::Responses, server, &folder, Some("First")),
                    own(Format::Responses, server, &folder, Some("Second")),
                )
            })
        }),
        ("own Responses: one name, two addresses", {
            let folder = Folder::new();
            two_servers(Wire::Responses, |a, b| {
                (own(Format::Responses, a, &folder, Some("Mine")), own(Format::Responses, b, &folder, Some("Mine")))
            })
        }),
        // Providers of the list: OpenAI itself, Anthropic itself, Azure's project and Databricks' gateway.
        ("openai: one address, two names", {
            let folder = Folder::new();
            one_server(Wire::Responses, |server| {
                (
                    listed("openai", &[], "gpt-6.1-sol", server, &folder, Some("First")),
                    listed("openai", &[], "gpt-6.1-sol", server, &folder, Some("Second")),
                )
            })
        }),
        ("anthropic: one address, two names", {
            let folder = Folder::new();
            one_server(Wire::Anthropic, |server| {
                (
                    listed("anthropic", &[], "claude-sonnet-5.5", server, &folder, Some("First")),
                    listed("anthropic", &[], "claude-sonnet-5.5", server, &folder, Some("Second")),
                )
            })
        }),
        ("azure_foundry: one address, two names", {
            let folder = Folder::new();
            one_server(Wire::Responses, |server| {
                (
                    listed("azure_foundry", &project, "gpt-5", server, &folder, Some("First")),
                    listed("azure_foundry", &project, "gpt-5", server, &folder, Some("Second")),
                )
            })
        }),
        ("azure_foundry: one name, two addresses", {
            let folder = Folder::new();
            one_server(Wire::Responses, |server| {
                (
                    listed(
                        "azure_foundry",
                        &[("HOST", "https://one.services.ai.azure.com/api/projects/p")],
                        "gpt-5",
                        server,
                        &folder,
                        None,
                    ),
                    listed(
                        "azure_foundry",
                        &[("HOST", "https://two.services.ai.azure.com/api/projects/p")],
                        "gpt-5",
                        server,
                        &folder,
                        None,
                    ),
                )
            })
        }),
        ("databricks_v2: one name, two addresses", {
            let folder = Folder::new();
            one_server(Wire::Responses, |server| {
                (
                    listed(
                        "databricks_v2",
                        &[("HOST", "https://one.cloud.databricks.com/")],
                        "databricks-gpt-5-5",
                        server,
                        &folder,
                        None,
                    ),
                    listed(
                        "databricks_v2",
                        &[("HOST", "https://two.cloud.databricks.com/")],
                        "databricks-gpt-5-5",
                        server,
                        &folder,
                        None,
                    ),
                )
            })
        }),
    ];
    for (case, pair) in cases {
        across(pair, case);
    }
}

fn identity(c: &Config) -> String {
    claude_switch_agent::provider::build(c).unwrap().provider.get_name().to_owned()
}

/// The identity is the connection's and nothing else's: the same connection keeps it under another
/// key, and it tells nothing of what it was made from.
#[test]
fn the_identity_is_opaque_and_never_made_of_a_key() {
    let folder = Folder::new();
    let server = FakeModel::start(Vec::new());
    let first = own(Format::Responses, &server, &folder, Some("First"));
    let a = identity(&first);
    assert_ne!(a, identity(&own(Format::Responses, &server, &folder, Some("Second"))), "two names under one address");
    let mut other_key = first.clone();
    other_key.api_key = Secret::new("sk-another-key-9876543210");
    assert_eq!(a, identity(&other_key), "a replaced key changes nothing");
    assert_ne!(a, identity(&own(Format::Anthropic, &server, &folder, Some("First"))), "another kind of provider");
    assert_ne!(a, identity(&own(Format::Responses, &server, &folder, None)), "a name is part of it");
    let listed = identity(&listed("openai", &[], "gpt-6.1-sol", &server, &folder, Some("First")));
    assert!(listed.starts_with("responses-") && listed.len() > 40, "{listed}");
    for part in ["openai", "First", "127.0.0.1", KEY] {
        assert!(!listed.contains(part) && !a.contains(part), "{part} can be read of the identity");
    }
}

/// What was saved under the names before (a provider's own name, or an identity made of the
/// address alone) is not the connection's now: it opens and goes on without that reasoning.
#[test]
fn a_session_saved_under_an_older_name_goes_on_without_that_reasoning() {
    // The identity an endpoint of the user's own had before: of its address and "key" alone.
    let older_own = |root: &str| {
        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
        let input = serde_json::to_vec(&(root, "key")).unwrap();
        format!("responses-{}", URL_SAFE_NO_PAD.encode(ring::digest::digest(&ring::digest::SHA256, &input).as_ref()))
    };
    let folder = Folder::new();
    let own_server = FakeModel::start(vec![Wire::Responses.reply(None, 7)]);
    let own = own(Format::Responses, &own_server, &folder, Some("First"));
    let listed_server = FakeModel::start(vec![Wire::Responses.reply(None, 8)]);
    let listed = listed("openai", &[], "gpt-6.1-sol", &listed_server, &folder, Some("First"));
    for (config, server, older) in
        [(own, &own_server, older_own(&own_server.url)), (listed, &listed_server, "openai".to_owned())]
    {
        assert_ne!(older, identity(&config), "the name before is not the connection now");
        let saved = Message::assistant()
            .with_text("Visible fixture.")
            .with_content(MessageContent::thinking("Summary.", "opaque-old"))
            .with_inference(InferenceMetadata {
                provider: older,
                requested_model: config.model.clone(),
                resolved_model: None,
                provider_session_id: None,
            });
        let history = Conversation::new_unvalidated(vec![Message::user().with_text("Begin."), saved]);
        let (wake, rx) = wake();
        let session = Session::open("identity", config, history, wake).unwrap();
        send_turn(&session, &rx, "After the change.");
        let input = server.model_requests()[0].json()["input"].to_string();
        assert!(input.contains("Visible fixture.") && !input.contains("opaque-old"), "{input}");
    }
}
