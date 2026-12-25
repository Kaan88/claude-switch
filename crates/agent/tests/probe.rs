//! N6: Settings › Native agent's model list and Test, against the scripted gateway.

use claude_switch_agent::fake::{self, FakeModel, Tokens};
use claude_switch_agent::probe::{self, Listed};
use claude_switch_agent::{Config, Format, Secret};
use serde_json::json;

const KEY: &str = "sk-probe-key-0123456789";

fn config(format: Format, url: &str) -> Config {
    Config::new(format, format!("{url}/v1"), Secret::new(KEY), "sonnet[1m]")
}

#[test]
fn the_model_list_is_read_in_both_formats() {
    let listed = json!({"object": "list", "data": [
        {"id": "sonnet[1m]", "object": "model", "type": "model", "display_name": "Sonnet"},
        {"id": "claude-opus-4-5", "object": "model", "type": "model", "display_name": "Opus"}
    ], "has_more": false});
    for format in [Format::Anthropic, Format::OpenAi] {
        let model = FakeModel::start(vec![]);
        model.set_models(200, listed.clone());
        let models = probe::models(&config(format, &model.url)).expect("models");
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert!(ids.contains(&"sonnet[1m]") && ids.contains(&"claude-opus-4-5"), "{format:?}: {models:?}");
        let request = &model.requests()[0];
        assert_eq!(request.method, "GET");
        assert!(
            request.path.ends_with(if format == Format::Anthropic { "/models?limit=1000" } else { "/models" }),
            "{}",
            request.path
        );
        match format {
            Format::Anthropic => assert_eq!(request.header("x-api-key"), Some(KEY)),
            Format::OpenAi | Format::Responses => {
                assert_eq!(request.header("authorization"), Some(format!("Bearer {KEY}").as_str()))
            }
        }
    }
}

#[test]
fn a_model_the_catalogue_knows_gets_its_window() {
    let model = FakeModel::start(vec![]);
    model.set_models(
        200,
        json!({"data": [{"id": "claude-opus-4-5", "type": "model"}, {"id": "gateway-only-name", "type": "model"}]}),
    );
    let models = probe::models(&config(Format::Anthropic, &model.url)).unwrap();
    let unknown = models.iter().find(|m| m.id == "gateway-only-name").unwrap();
    assert_eq!(
        unknown,
        &Listed {
            id: "gateway-only-name".into(),
            window: None,
            live_window: false,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None
        }
    );
    let known = models.iter().find(|m| m.id == "claude-opus-4-5").unwrap();
    assert!(known.window.is_some_and(|w| w >= 100_000), "{known:?}");
}

#[test]
fn an_id_with_an_effort_at_its_end_gets_its_models_window() {
    let model = FakeModel::start(vec![]);
    let read = |ids: &[&str]| {
        let data: Vec<_> = ids.iter().map(|id| json!({"id": id, "type": "model"})).collect();
        model.set_models(200, json!({"data": data}));
        probe::models(&config(Format::OpenAi, &model.url)).unwrap()
    };
    // `sonnet[1m]`-like names aside, the catalogue does not know these ids themselves.
    let base = read(&["claude-opus-4-5"])[0].window;
    assert!(base.is_some());
    for end in ["low", "medium", "high", "xhigh"] {
        assert_eq!(read(&[&format!("claude-opus-4-5-{end}")])[0].window, base, "{end}");
    }
    assert_eq!(read(&["gateway-only-name-high"])[0].window, None, "nothing is guessed");
}

#[test]
fn a_chatgpt_sign_ins_list_is_read() {
    let model = FakeModel::start(vec![]);
    model.set_models(
        200,
        json!({"models": [{"slug": "internal", "visibility": "hide"},
                          {"slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol", "visibility": "list"}]}),
    );
    let models = probe::models(&config(Format::Responses, &model.url)).unwrap();
    assert_eq!(models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["gpt-6.2-sol"]);
}

/// The list of a ChatGPT sign-in names the levels in fields of its own. Those a native tab does not
/// have (`ultra`) are left out.
#[test]
fn a_chatgpt_sign_ins_list_gives_the_effort_levels() {
    let level = |name: &str| json!({"effort": name, "description": "How long it thinks"});
    let levels = ["low", "medium", "high", "xhigh", "max", "ultra"].map(level);
    let model = FakeModel::start(vec![]);
    model.set_models(
        200,
        json!({"models": [
            {"slug": "gpt-6.2-sol", "visibility": "list", "default_reasoning_level": "low",
             "supported_reasoning_levels": levels},
            {"slug": "gpt-plain", "visibility": "list", "default_reasoning_level": null,
             "supported_reasoning_levels": []}]}),
    );
    let models = probe::models(&config(Format::Responses, &model.url)).unwrap();
    assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh", "max"]);
    // `default_reasoning_level` is what Codex sends by itself, not what the service does without one.
    assert_eq!(models[0].default_effort, None);
    assert_eq!((models[1].efforts.len(), models[1].default_effort.as_deref()), (0, None));
}

#[test]
fn a_window_the_endpoint_gives_wins() {
    let model = FakeModel::start(vec![]);
    model.set_models(200, json!({"data": [{"id": "sonnet[1m]", "context_window": 1_000_000}, {"id": "gpt-6", "context_length": 400_000}]}));
    let models = probe::models(&config(Format::OpenAi, &model.url)).unwrap();
    assert_eq!(
        models[0],
        Listed {
            id: "sonnet[1m]".into(),
            window: Some(1_000_000),
            live_window: true,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None
        }
    );
    assert_eq!(
        models[1],
        Listed {
            id: "gpt-6".into(),
            window: Some(400_000),
            live_window: true,
            efforts: Vec::new(),
            image_input: None,
            gateway_provider: None,
            default_effort: None
        }
    );
}

#[test]
fn effort_levels_are_read_from_the_models_capabilities() {
    let model = FakeModel::start(vec![]);
    let yes = json!({"supported": true});
    model.set_models(
        200,
        json!({"data": [{"id": "sonnet", "capabilities": {"effort": {"supported": true, "low": yes, "max": yes,
            "medium": {"supported": false}}}}]}),
    );
    let models = probe::models(&config(Format::Anthropic, &model.url)).unwrap();
    assert_eq!(models[0].efforts, ["low", "max"]);
}

#[test]
fn an_advertised_default_effort_is_read_and_none_stays_none() {
    let model = FakeModel::start(vec![]);
    model.set_models(
        200,
        json!({"data": [{"id": "a", "default_effort": "high"}, {"id": "b", "default_effort": null}, {"id": "c"},
            {"id": "d", "default_effort": "bogus"}]}),
    );
    let models = probe::models(&config(Format::Anthropic, &model.url)).unwrap();
    let defaults: Vec<_> = models.iter().map(|m| m.default_effort.as_deref()).collect();
    assert_eq!(defaults, [Some("high"), None, None, None]);
}

/// What Settings > Test sends is what a tab on Default sends, by the model's name.
#[test]
fn a_default_request_asks_for_what_each_model_takes() {
    let sent = |format: Format, name: &str| {
        let turn = match format {
            Format::Anthropic => fake::anthropic_turn(&["OK"], &[], Tokens::default()),
            _ => fake::openai_turn(&["OK"], &[], None),
        };
        let model = FakeModel::start(vec![turn]);
        let mut c = config(format, &model.url);
        c.model = name.into();
        probe::test(&c).unwrap();
        model.model_requests()[0].json()
    };
    // Known and adaptive: thinking as the model takes it, its text kept, no effort.
    for name in ["claude-opus-4-8", "claude-sonnet-5-5"] {
        let body = sent(Format::Anthropic, name);
        assert_eq!(
            (&body["thinking"]["type"], &body["thinking"]["display"]),
            (&json!("adaptive"), &json!("summarized"))
        );
        assert!(body.get("output_config").is_none(), "{name}: {body}");
    }
    // The gateway's own names: thinking asked for, or the gateway thinks not at all.
    for name in ["sonnet[1m]", "opus"] {
        let body = sent(Format::Anthropic, name);
        assert_eq!(body["thinking"], json!({"type": "adaptive", "display": "summarized"}), "{name}");
        assert!(body.get("output_config").is_none(), "{name}: {body}");
    }
    // Models that refuse adaptive thinking, and names of no Claude model: neither field.
    for name in ["claude-opus-4-5", "claude-haiku-4-5", "claude-sonnet-4-5", "my-local-model"] {
        let body = sent(Format::Anthropic, name);
        assert!(body.get("thinking").is_none() && body.get("output_config").is_none(), "{name}: {body}");
    }
    // Claude over Chat Completions is sent a level; another model is not.
    assert_eq!(sent(Format::OpenAi, "sonnet")["reasoning_effort"], "high");
    assert!(sent(Format::OpenAi, "gpt-6.2-sol").get("reasoning_effort").is_none());
}

#[test]
fn test_sends_one_request_and_reads_the_answer() {
    let model =
        FakeModel::start(vec![fake::anthropic_turn(&["OK"], &[], Tokens { input: 5, output: 1, ..Tokens::default() })]);
    assert_eq!(probe::test(&config(Format::Anthropic, &model.url)).unwrap(), "OK");
    assert_eq!(model.model_requests().len(), 1);
}

#[test]
fn a_refused_key_is_reported_without_the_key() {
    for format in [Format::Anthropic, Format::OpenAi] {
        let anthropic = format == Format::Anthropic;
        let echo = format!("invalid x-api-key {KEY}");
        let model = FakeModel::start(vec![fake::error(anthropic, 401, "authentication_error", &echo)]);
        let why = probe::test(&config(format, &model.url)).unwrap_err();
        assert!(!why.contains(KEY), "{why}");
        let model = FakeModel::start(vec![]);
        model.set_models(401, json!({"error": {"type": "authentication_error", "message": echo}}));
        let why = probe::models(&config(format, &model.url)).unwrap_err();
        assert!(!why.contains(KEY), "{why}");
    }
}

#[test]
fn complete_sends_the_system_text_and_no_tools() {
    let model = FakeModel::start(vec![fake::anthropic_turn(&["{\"goal\":\"x\"}"], &[], Tokens::default())]);
    let out = probe::complete(&config(Format::Anthropic, &model.url), "Summarize only.", "the evidence").unwrap();
    assert_eq!(out, "{\"goal\":\"x\"}");
    let body = model.model_requests()[0].json();
    assert!(body.to_string().contains("Summarize only.") && body.to_string().contains("the evidence"), "{body}");
    assert!(body.get("tools").is_none_or(|t| t.as_array().is_none_or(|a| a.is_empty())), "{body}");
}

#[test]
fn explicit_image_support_belongs_to_the_exact_route() {
    let server = FakeModel::start(vec![]);
    server.set_models(
        200,
        json!({"data":[
            {"id":"sonnet","capabilities":{"image_input":{"supported":false}}},
            {"id":"other:sonnet","capabilities":{"image_input":{"supported":true}}},
            {"id":"unknown"}
        ]}),
    );
    let mut cfg = config(Format::Anthropic, &server.url);
    let models = probe::models(&cfg).unwrap();
    assert_eq!(models.iter().map(|m| m.image_input).collect::<Vec<_>>(), [Some(false), Some(true), None]);
    cfg.model_images = models.into_iter().filter_map(|m| Some((m.id, m.image_input?))).collect();
    cfg.model = "sonnet".into();
    assert!(!cfg.supports_pictures());
    cfg.model = "other:sonnet".into();
    assert!(cfg.supports_pictures());
}
