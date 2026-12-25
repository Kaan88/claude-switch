This is the Apache-2.0 source of `oi-kit-provider-types 0.1.0-alpha.16` from crates.io.
The source revision is `766923df7a16679ee430eac43c9fc9c73caf4b33`. See LICENSE.

Claude Switch enables `explicit-images-only` to disable file discovery in the
OpenAI and Databricks text formatters. Explicit image parts still use oi-kit's
conversion. Replace this patch when oi-kit offers the same behavior upstream.

`formats/anthropic.rs`: with no thinking effort set, an adaptive Claude model keeps thinking
adaptive and no `output_config.effort` is sent (upstream sends `thinking: disabled`, or effort
`high` for always-on models). Switch's "Default" effort is the model's own default.

`retry.rs`, `errors.rs`, `conversation/message.rs`: a service that refuses only for a moment (429 with
a short `Retry-After`, `ProviderError::busy`) is waited for with growing waits inside a turn
(`retry::patient`), and the failure that is left says so. A request the service refused for good
(`retry::refused_for_good`, heard by `oi-kit-providers` and Switch's Responses client) is not sent
again; only the one new try after refreshed credentials stays, and the tries `Patience::settling` allows
right after the caller gave a request up. Its text then ends in `retry::REFUSED`. Everything else is tried again as
upstream does. Switch reads the log lines of `retry.rs` (`crates/agent/src/retry.rs`).

`alive.rs`: the streaming parsers of `formats/` (Anthropic, Google, OpenAI, Responses; Ollama uses
OpenAI's) tell of every line of an answer, also of thinking and tool arguments, which they give
nothing for. Switch shows how long a service has been silent by it.

`formats/openai.rs`, `formats/anthropic.rs`: a conversation refused as too long in an open stream is
`ContextLengthExceeded`, as it is when refused with a status. Upstream makes a server or request error of it.

`conversation/token_usage.rs`, `formats/openai.rs`, `formats/openai_responses.rs`, `formats/google.rs`:
`Usage::reasoning_tokens` keeps the thinking tokens a service reports. They are part of `output_tokens`,
never on top of it. A Chat Completions service may count them outside `completion_tokens`: only when its
total is prompt + completion + reasoning are they added to the output, as upstream already does for
Gemini. Upstream does not keep the number.
