//! What a provider's client sends where, with the process's environment full of other values:
//! nothing in it is read, every preset's requests go to the address listed here, and the key stays
//! there. One test, alone in its process, since it changes the environment.

use std::time::Duration;

use claude_switch_agent::fake::{FakeModel, Reply};
use claude_switch_agent::providers::{self, Choice, Family, Key};
use claude_switch_agent::{Config, Secret, probe};
use serde_json::json;

const KEY: &str = "sk-entered-in-switch-0123456789";

/// Where each definition's model requests go, written out: when the pinned oi-kit moves and an
/// address changes, this says so, and the change is looked at before keys are sent there.
/// `mine.example` stands for an address the user types.
const ADDRESSES: &[(&str, &str)] = &[
    ("aigateway", "https://api.aigateway.sh/v1/chat/completions"),
    ("aihubmix", "https://aihubmix.com/v1/chat/completions"),
    ("aimlapi", "https://api.aimlapi.com/v1/chat/completions"),
    ("alibaba", "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions"),
    ("amazeeai", "https://mine.example/v1/chat/completions"),
    ("atomic_chat", "http://localhost:1337/v1/chat/completions"),
    ("celeris", "https://inference.celeris.ai/celeris-1/v1/chat/completions"),
    ("cerebras", "https://api.cerebras.ai/v1/chat/completions"),
    ("cortecs", "https://api.cortecs.ai/v1/chat/completions"),
    ("custom_deepseek", "https://api.deepseek.com/v1/chat/completions"),
    ("empiriolabs", "https://api.empiriolabs.ai/v1/chat/completions"),
    ("eurouter", "https://api.eurouter.ai/api/v1/chat/completions"),
    ("fireworks-ai", "https://api.fireworks.ai/inference/v1/chat/completions"),
    ("friendli", "https://api.friendli.ai/serverless/v1/chat/completions"),
    ("futurmix", "https://futurmix.ai/v1/chat/completions"),
    ("groq", "https://api.groq.com/openai/v1/chat/completions"),
    ("iflytek", "https://spark-api-open.xf-yun.com/v1/chat/completions"),
    ("iflytek_astron", "https://maas-token-api.cn-huabei-1.xf-yun.com/v2/chat/completions"),
    ("inception", "https://api.inceptionlabs.ai/v1/chat/completions"),
    ("ionet", "https://api.intelligence.io.solutions/api/v1/chat/completions"),
    ("lemonade", "http://localhost:13305/v1/chat/completions"),
    ("llama_swap", "http://localhost:8080/v1/chat/completions"),
    ("llmman", "http://127.0.0.1:17434/v1/chat/completions"),
    ("lmstudio", "http://localhost:1234/v1/chat/completions"),
    ("lynkr", "http://localhost:8081/v1/chat/completions"),
    ("meta", "https://api.meta.ai/v1/chat/completions"),
    ("minimax", "https://api.minimax.io/anthropic/v1/messages"),
    ("mistral", "https://api.mistral.ai/v1/chat/completions"),
    ("moonshot", "https://api.moonshot.cn/v1/chat/completions"),
    ("nearai", "https://cloud-api.near.ai/v1/chat/completions"),
    ("novita", "https://api.novita.ai/openai/chat/completions"),
    ("nvidia", "https://integrate.api.nvidia.com/v1/chat/completions"),
    ("ollama_cloud", "https://ollama.com/v1/chat/completions"),
    ("omlx", "http://localhost:8000/v1/chat/completions"),
    ("onysoft", "https://api.onysoft.com/v1/chat/completions"),
    ("opencode_go", "https://opencode.ai/zen/go/v1/chat/completions"),
    ("opencode_zen", "https://opencode.ai/zen/v1/chat/completions"),
    ("opper", "https://api.opper.ai/v3/compat/chat/completions"),
    ("orcarouter", "https://api.orcarouter.ai/v1/chat/completions"),
    ("ovhcloud", "https://oai.endpoints.kepler.ai.cloud.ovh.net/v1/chat/completions"),
    ("perplexity", "https://api.perplexity.ai/v1/chat/completions"),
    ("pleumrouter", "https://router.pleum.ai/v1/chat/completions"),
    ("routerplex", "https://api.routerplex.com/v1/chat/completions"),
    ("routstr", "https://api.routstr.com/v1/chat/completions"),
    ("sakana", "https://api.sakana.ai/v1/chat/completions"),
    ("saladcloud", "https://ai.salad.cloud/v1/chat/completions"),
    ("saygm", "https://api.saygm.com/v1/chat/completions"),
    ("scaleway", "https://api.scaleway.ai/v1/chat/completions"),
    ("tanzu_ai", "https://mine.example/openai/v1/chat/completions"),
    ("custom_tensorix", "https://api.tensorix.ai/v1/chat/completions"),
    ("together", "https://api.together.xyz/v1/chat/completions"),
    ("trustedrouter", "https://api.trustedrouter.com/v1/chat/completions"),
    ("venice", "https://api.venice.ai/api/v1/chat/completions"),
    ("vercel_ai_gateway", "https://ai-gateway.vercel.sh/v1/chat/completions"),
    ("zai", "https://api.z.ai/api/anthropic/v1/messages"),
    ("zai_coding_plan", "https://api.z.ai/api/coding/paas/v4/chat/completions"),
    ("zhipu", "https://open.bigmodel.cn/api/paas/v4/chat/completions"),
];

fn config(id: &str, server: &FakeModel) -> Config {
    let preset = providers::find(id).unwrap();
    let typed = preset.fields.iter().filter(|f| f.default.is_none());
    let values = typed.map(|f| (f.id.clone(), "https://mine.example".to_owned())).collect();
    let mut c = Config::for_provider(Choice { id: id.into(), values }, Secret::new(KEY), "some-model");
    c.reroute = Some(server.url.clone());
    c
}

#[test]
fn every_preset_sends_the_entered_key_to_its_own_address_whatever_the_environment_says() {
    // SAFETY: the only test of this process, and nothing has started a thread yet.
    unsafe {
        for p in providers::all() {
            for name in p.fields.iter().map(|f| f.id.as_str()).chain([p.key_env.as_str()]).filter(|n| !n.is_empty()) {
                std::env::set_var(name, "http://from-the-environment.invalid");
            }
        }
        for name in
            ["OPENAI_BASE_URL", "OPENAI_HOST", "ANTHROPIC_HOST", "DATABRICKS_HOST", "SNOWFLAKE_HOST", "GOOGLE_HOST"]
        {
            std::env::set_var(name, "http://from-the-environment.invalid");
        }
        // oi-kit waits between tries unless this says not to; a wait is all it changes.
        std::env::set_var("GOOSE_PROVIDER_SKIP_BACKOFF", "true");
    }

    let definitions = providers::all()
        .iter()
        .filter(|p| oi_kit_providers::declarative::fixed_provider_configs().unwrap().iter().any(|d| d.name == p.id));
    let mut listed: Vec<&str> = definitions.map(|p| p.id.as_str()).collect();
    let mut written: Vec<&str> = ADDRESSES.iter().map(|(id, _)| *id).collect();
    listed.sort();
    written.sort();
    assert_eq!(listed, written, "a definition came or went: look at its address and write it here");

    for (id, address) in ADDRESSES {
        let preset = providers::find(id).unwrap();
        let server = FakeModel::start(vec![]);
        let _ = probe::test(&config(id, &server));
        let requests = server.model_requests();
        let request =
            requests.iter().find(|r| !r.path.ends_with("/api/show")).unwrap_or_else(|| panic!("{id} sent nothing"));
        assert_eq!(request.header("x-asked-for"), Some(*address), "{id}");
        let keyed = match (preset.key, preset.family) {
            (Key::None, _) => None,
            (_, Family::Anthropic) => request.header("x-api-key"),
            _ => request.header("authorization").map(|v| v.trim_start_matches("Bearer ")),
        };
        assert_eq!(keyed, (preset.key != Key::None).then_some(KEY), "{id}");
        for r in server.requests() {
            let all = format!("{:?}{}", r.headers, String::from_utf8_lossy(&r.body));
            assert!(!all.contains("from-the-environment"), "{id}: {all}");
        }
    }

    // A redirect to another address is not followed, so the key does not go along.
    for id in [
        "groq",
        "minimax",
        "google",
        "openrouter",
        "openai",
        "anthropic",
        "azure_foundry",
        "databricks",
        "databricks_v2",
        "snowflake",
    ] {
        let elsewhere = FakeModel::start(vec![]);
        let to = format!("{}/v1/messages", elsewhere.url);
        let away = || Reply::status_with(307, &[("location", to.as_str())], json!({}));
        let server = FakeModel::start((0..8).map(|_| away()).collect());
        let mut c = config(id, &server);
        if let Some(choice) = c.provider.as_mut().filter(|c| c.id == "snowflake") {
            choice.values[0].1 = "account".into();
        }
        if id == "azure_foundry" {
            // The kind of address that takes the key in a header of its own.
            c.provider.as_mut().unwrap().values[0].1 = "https://r.services.ai.azure.com".into();
        }
        assert!(probe::test(&c).is_err(), "{id}");
        assert!(!server.model_requests().is_empty(), "{id} was asked");
        std::thread::sleep(Duration::from_millis(20));
        assert!(elsewhere.requests().is_empty(), "{id} followed a redirect with the key");
    }
}
