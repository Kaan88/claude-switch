//! N0: the pinned oi-kit crates build, a provider of each wire format can be made against a base
//! URL, and an empty step list can be stepped. Nothing is sent anywhere.

use std::time::Duration;

use oi_kit_agent::machine::{MachineSession, StateMachine};
use oi_kit_agent::operation::{ConversationEffect, Emitter, RunStatus};
use oi_kit_provider_types::conversation::Conversation;
use oi_kit_providers::anthropic::AnthropicProviderBuilder;
use oi_kit_providers::api_client::{ApiClient, AuthMethod};
use oi_kit_providers::openai::OpenAiProviderBuilder;

struct Empty {
    conversation: Conversation,
}

impl MachineSession for Empty {
    fn id(&self) -> &str {
        "n0"
    }
    fn conversation(&self) -> Option<&Conversation> {
        Some(&self.conversation)
    }
}

fn client(base: &str, auth: AuthMethod) -> ApiClient {
    ApiClient::with_timeout_and_tls(base.to_string(), auth, Duration::from_secs(5), None)
        .expect("the client builds with ring as the process provider")
}

#[test]
fn both_wire_formats_build_against_a_base_url() {
    claude_switch_agent::runtime::install_crypto();
    let openai =
        OpenAiProviderBuilder::new(client("https://gateway.invalid", AuthMethod::BearerToken("sk-test".into())))
            .name("gateway-openai")
            .build();
    let anthropic = AnthropicProviderBuilder::new(client(
        "https://gateway.invalid",
        AuthMethod::ApiKey { header_name: "x-api-key".into(), key: "sk-test".into() },
    ))
    .name("gateway-anthropic")
    .build();
    // Debug never prints the key.
    assert!(!format!("{openai:?}").contains("sk-test"));
    drop(anthropic);
}

#[test]
fn an_empty_step_list_yields() {
    let rt = claude_switch_agent::runtime::get();
    rt.block_on(async {
        let cancel = tokio_util::sync::CancellationToken::new();
        let machine: StateMachine<'_, Empty, ConversationEffect> = StateMachine::new(Vec::new(), cancel.clone());
        let (tx, _events) = tokio::sync::mpsc::unbounded_channel();
        let emit = Emitter::new(tx, cancel);
        let session = Empty { conversation: Conversation::empty() };
        let result = machine.step(&session, &emit).await.unwrap();
        assert!(matches!(result.status, RunStatus::Yielded));
        assert!(result.effects.is_empty());
    });
}
