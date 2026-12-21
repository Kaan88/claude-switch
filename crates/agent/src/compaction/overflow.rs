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

/// True when `text` is a provider refusal saying the prompt/conversation exceeded the model's
/// context window (covering Anthropic, OpenAI, Gemini, DeepSeek, Groq, Mistral, Ollama,
/// OpenRouter, Bedrock, Vertex, Azure and gateways).
pub(crate) fn is_context_too_long_text(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if lower.is_empty() {
        return false;
    }
    // Never mistake per-minute rate limits or quota errors for a context-window refusal.
    if lower.contains("rate limit")
        || lower.contains("tokens per minute")
        || lower.contains("requests per minute")
        || lower.contains("per minute")
        || lower.contains("tpm")
    {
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
        "too many tokens",
        "token limit exceeded",
        "maximum token limit",
        "exceeds the maximum number of tokens",
        "request too large",
        "payload too large",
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
    lower.contains("messages resulted in") && lower.contains("tokens")
}

pub(crate) fn is_context_too_long(kind: Option<MessageErrorKind>, text: &str) -> bool {
    kind == Some(MessageErrorKind::ContextLengthExceeded) || is_context_too_long_text(text)
}

pub(crate) fn is_provider_context_too_long(err: &ProviderError) -> bool {
    matches!(err, ProviderError::ContextLengthExceeded(_)) || is_context_too_long_text(&err.to_string())
}

/// Extracts an explicit token limit from a provider error when it states one, e.g.
/// `"prompt is too long: 215000 tokens > 200000 maximum"` or
/// `"maximum context length is 128000 tokens"` or `"tokens allowed (128000)"`.
pub(crate) fn reported_context_limit(text: &str) -> Option<u64> {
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
        "tokens allowed (",
        "limit is ",
        "limit of ",
    ] {
        if let Some((_, tail)) = lower.split_once(marker)
            && let Some(n) = parse_first(tail)
        {
            return Some(n);
        }
    }
    if let Some((_, tail)) = lower.split_once('>')
        && (tail.contains("maximum") || tail.contains("max") || tail.contains("limit"))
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
    fn recognizes_provider_context_refusals_and_ignores_rate_limits() {
        for msg in [
            "prompt is too long: the conversation is longer than the model's context window",
            "prompt is too long: 215000 tokens > 200000 maximum",
            "This model's maximum context length is 128000 tokens. However, your messages resulted in 135000 tokens.",
            "The input token count (150000) exceeds the maximum number of tokens allowed (128000)",
            "Error 400: context_length_exceeded",
            "Request too large for model on tokens",
            "Input is too long for requested model.",
        ] {
            assert!(is_context_too_long_text(msg), "should detect: {msg}");
        }
        for msg in [
            "Rate limit exceeded: too many tokens per minute",
            "Request too large: tokens per minute (TPM): Limit 30000",
            "Authentication failed: invalid api key",
            "Internal server error",
        ] {
            assert!(!is_context_too_long_text(msg), "must not misclassify: {msg}");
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
