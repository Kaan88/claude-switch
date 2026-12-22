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
            gateway: None,
            default_effort: None
        }
    );
    let known = models.iter().find(|m| m.id == "claude-opus-4-5").unwrap();
    assert!(known.window.is_some_and(|w| w >= 100_000), "{known:?}");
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
            gateway: None,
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
            gateway: None,
            default_effort: None
        }
    );
}

#[test]
fn gateway_routes_override_catalogue_assumptions() {
    let server = FakeModel::start(vec![]);
    server.set_models(200, json!({"data":[
        {"id":"claude-opus-5-5","owned_by":"model-gateway","gateway_provider":"Antigravity","capabilities":{"image_input":{"supported":false}}},
        {"id":"claude:claude-opus-5-5","owned_by":"model-gateway","gateway_provider":"Claude","capabilities":{"image_input":{"supported":true}}}
    ]}));
    let rows = probe::models(&config(Format::Anthropic, &server.url)).unwrap();
    assert_eq!(rows[0].gateway, Some(("Antigravity".into(), false)));
    assert_eq!(rows[1].gateway, Some(("Claude".into(), true)));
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
