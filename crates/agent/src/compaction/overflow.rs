//! Context-window overflow recognition across providers and lowering the effective window.

use oi_kit_provider_types::conversation::message::{Message, MessageContent, MessageErrorKind};
use oi_kit_provider_types::errors::ProviderError;

const MIN_WINDOW: u64 = 1_024;
const MAX_WINDOW: u64 = 10_000_000;

/// Concatenated error text stored on an assistant error message.
pub(crate) fn message_error_text(m: &Message) -> String {
    m.content
        .iter()
        .filter_map(|c| match c {
            MessageContent::Error(e) => Some(e.message.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// True when `text` is a provider refusal specifically about context/prompt length exceeding the
/// model's context window (covering Anthropic, OpenAI, Gemini, DeepSeek, Groq, Mistral, Ollama,
/// OpenRouter, Bedrock, Vertex, Azure and gateways).
///
/// Transport/HTTP body-size limits, image/file size limits, output-token limits, quota, billing
/// and rate-limit failures are explicitly excluded so they never lower a model's context window.
pub(crate) fn is_context_too_long_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.is_empty() || is_another_limit(&lower) {
        return false;
    }
    const PHRASES: &[&str] = &[
        "prompt is too long",
        "prompt too long",
        "input is too long",
        "input too long",
        "conversation is too long",
        "conversation too long",
        "longer than the model's context",
        "longer than the model\u{2019}s context",
        "context_length_exceeded",
        "context length exceeded",
        "maximum context length",
        "max context length",
        "max_context_length",
        "exceeds the context window",
        "exceeds context window",
        "exceeded context window",
        "exceeds the model's context",
        "exceeds the model\u{2019}s context",
        "exceeds the maximum context",
        "exceeds maximum context",
        "reduce the length of the messages",
    ];
    if PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }
    if lower.contains("context window")
        && ["exceed", "too long", "full", "limit", "larger", "longer"].iter().any(|w| lower.contains(w))
    {
        return true;
    }
    if lower.contains("input token count") && (lower.contains("exceed") || lower.contains("limit")) {
        return true;
    }
    if (lower.contains("prompt exceeds") || lower.contains("input exceeds")) && lower.contains("token") {
        return true;
    }
    if lower.contains("messages resulted in") && lower.contains("tokens") {
        return true;
    }
    // Generic token-limit phrases count only with explicit context/prompt/input/messages evidence.
    let has_context_subject = lower.contains("context")
        || lower.contains("prompt")
        || lower.contains("input token")
        || lower.contains("messages");
    has_context_subject
        && ["too many tokens", "token limit exceeded", "maximum token limit", "exceeds the maximum number of tokens"]
            .iter()
            .any(|p| lower.contains(p))
}

/// Whether a refusal (lower case) names a limit that is not the model's context window.
fn is_another_limit(lower: &str) -> bool {
    const EXCLUDE: &[&str] = &[
        // Rate limits, quotas and billing
        "rate limit",
        "rate_limit",
        "tokens per minute",
        "requests per minute",
        "per minute",
        "tpm",
        "rpm",
        "quota",
        "insufficient_quota",
        "billing",
        "credit balance",
        "too many requests",
        "status 429",
        "http 429",
        "error 429",
        // HTTP / transport body-size and media-size limits (never context window exhaustion)
        "payload too large",
        "request entity too large",
        "content too large",
        "body too large",
        "request body",
        "entity too large",
        "status 413",
        "http 413",
        "error 413",
        "413 ",
        "max_image_size",
        "image exceeds",
        "image too large",
        "file too large",
        "exceeds maximum size",
        "size limit",
        "mb limit",
        "bytes",
        // Output / completion token limits (not context-window length)
        "max_tokens",
        "max_output_tokens",
        "max_completion_tokens",
        "output token",
        "output length",
        "completion token",
    ];
    EXCLUDE.iter().any(|p| lower.contains(p))
}

/// Whether the request is worth a summary and one more try.
pub(crate) fn is_context_too_long(kind: Option<MessageErrorKind>, text: &str) -> bool {
    kind == Some(MessageErrorKind::ContextLengthExceeded) || is_context_too_long_text(text)
}

/// What the provider said, without the words oi-kit puts around every error of the kind
/// `ContextLengthExceeded` (`Message::from_provider_error`).
fn provider_words(text: &str) -> &str {
    let text = text.trim();
    let text = text.strip_suffix("The conversation is too long for the model's context window.").unwrap_or(text);
    text.strip_prefix("Context length exceeded:").unwrap_or(text).trim()
}

/// Whether the refusal says something about the model's context window, so that a lower one may be
/// remembered. The kind alone does not: oi-kit gives it to every HTTP 413, also to a gateway's
/// limit on the bytes of a request.
pub(crate) fn names_context_window(kind: Option<MessageErrorKind>, text: &str) -> bool {
    let own = provider_words(text);
    if is_context_too_long_text(own) {
        return true;
    }
    let lower = own.to_ascii_lowercase();
    kind == Some(MessageErrorKind::ContextLengthExceeded)
        && !is_another_limit(&lower)
        && ["context", "prompt length", "prompt token", "input length", "input token"].iter().any(|w| lower.contains(w))
}

pub(crate) fn is_provider_context_too_long(err: &ProviderError) -> bool {
    matches!(err, ProviderError::ContextLengthExceeded(_)) || is_context_too_long_text(&err.to_string())
}

/// Extracts an explicit context-window token limit from a provider error when it states one, e.g.
/// `"prompt is too long: 215000 tokens > 200000 maximum"` or
/// `"maximum context length is 128000 tokens"` or `"tokens allowed (128000)"`.
/// Generic `"limit is"` / `"limit of"` fields without context wording are never parsed.
pub(crate) fn reported_context_limit(text: &str) -> Option<u64> {
    if !is_context_too_long_text(text) {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let parse_first = |after: &str| -> Option<u64> {
        let trimmed = after.trim_start_matches(|c: char| !c.is_ascii_digit());
        let end = trimmed.bytes().take_while(|b| b.is_ascii_digit() || *b == b',' || *b == b'_').count();
        if end == 0 {
            return None;
        }
        let digits: String = trimmed[..end].chars().filter(char::is_ascii_digit).collect();
        let n = digits.parse::<u64>().ok()?;
        (MIN_WINDOW..=MAX_WINDOW).contains(&n).then_some(n)
    };
    for marker in [
        "maximum context length is ",
        "max context length is ",
        "max_context_length is ",
        "context window is ",
        "context window of ",
        "context limit is ",
        "context limit of ",
        "tokens allowed (",
    ] {
        if let Some((_, tail)) = lower.split_once(marker)
            && let Some(n) = parse_first(tail)
        {
            return Some(n);
        }
    }
    if let Some((head, tail)) = lower.split_once('>')
        && head.contains("token")
        && (tail.contains("maximum") || tail.contains("max") || tail.contains("context"))
        && let Some(n) = parse_first(tail)
    {
        return Some(n);
    }
    None
}

/// Computes a strictly lower effective context window after the provider refused a request as too
/// long. Uses an explicit reported limit when the error gives one; otherwise steps below both the
/// previous window and the rejected request's token size.
pub(crate) fn lowered_window(previous: Option<u64>, rejected_tokens: u64, error_text: &str) -> u64 {
    let prev = crate::config::effective_window(previous);
    let max_next = prev.saturating_sub(1).max(MIN_WINDOW);
    if let Some(limit) = reported_context_limit(error_text) {
        return limit.min(max_next).max(MIN_WINDOW);
    }
    let ceiling = if rejected_tokens > 0 && rejected_tokens < prev { rejected_tokens } else { prev };
    (ceiling.saturating_mul(4) / 5).max(MIN_WINDOW).min(max_next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_provider_context_refusals_and_ignores_unrelated_limits() {
        for msg in [
            "prompt is too long: the conversation is longer than the model's context window",
            "prompt is too long: 215000 tokens > 200000 maximum",
            "This model's maximum context length is 128000 tokens. However, your messages resulted in 135000 tokens.",
            "The input token count (150000) exceeds the maximum number of tokens allowed (128000)",
            "Error 400: context_length_exceeded",
            "Input is too long for requested model.",
            "Prompt has too many tokens for this model.",
        ] {
            assert!(is_context_too_long_text(msg), "should detect: {msg}");
        }
        for msg in [
            "Rate limit exceeded: too many tokens per minute",
            "Request too large: tokens per minute (TPM): Limit 30000",
            "Payload too large",
            "HTTP 413 Request Entity Too Large",
            "Request too large for gateway",
            "Request body exceeds 10485760 bytes",
            "Image exceeds max_image_size of 5 MB",
            "max_tokens: 16384 exceeds model max_output_tokens limit of 8192",
            "Output token limit exceeded: limit is 4096",
            "Quota exceeded: monthly token limit exceeded",
            "Insufficient_quota: credit balance too low",
            "Authentication failed: invalid api key",
            "Internal server error",
        ] {
            assert!(!is_context_too_long_text(msg), "must not misclassify: {msg}");
            assert_eq!(reported_context_limit(msg), None, "must not parse limit from: {msg}");
        }
        assert_eq!(reported_context_limit("prompt is too long; gateway limit is 4096"), None);
    }

    /// The words oi-kit adds to the error speak of the context window whatever the provider said.
    #[test]
    fn only_the_providers_own_words_name_the_context_window() {
        let named = |details: &str| {
            let m = Message::from_provider_error(&ProviderError::ContextLengthExceeded(details.into()));
            assert!(is_context_too_long(m.error_kind(), &message_error_text(&m)), "summary and retry: {details}");
            names_context_window(m.error_kind(), &message_error_text(&m))
        };
        for size in
            ["", "Request exceeds the maximum size", "413 Request Entity Too Large", "Request is too big (id 7)"]
        {
            assert!(!named(size), "a limit on the request's bytes: {size:?}");
        }
        for window in [
            "prompt is too long: 215000 tokens > 200000 maximum",
            "Responses API error: {\"code\":\"context_length_exceeded\"}",
            "the request exceeds the available context size, try increasing it",
        ] {
            assert!(named(window), "the model's window: {window}");
        }
    }

    #[test]
    fn lowers_window_using_reported_limit_or_rejected_size() {
        assert_eq!(
            lowered_window(Some(1_000_000), 220_000, "prompt is too long: 215000 tokens > 200000 maximum"),
            200_000
        );
        assert_eq!(
            lowered_window(Some(1_000_000), 140_000, "This model's maximum context length is 128000 tokens."),
            128_000
        );
        assert_eq!(
            lowered_window(
                Some(1_000_000),
                200_000,
                "prompt is too long: the conversation is longer than the model's context window"
            ),
            160_000
        );
        // Never stays equal or grows when already at or above prev.
        assert!(lowered_window(Some(200_000), 250_000, "prompt is too long") < 200_000);
    }
}
