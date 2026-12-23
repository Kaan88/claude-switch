use pulldown_cmark::{Event, Options, Parser, TagEnd};
use serde::Serialize;

/// Only these tags cross to the browser, with no attributes. Links and images contribute text.
#[derive(Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub(super) enum Token<'a> {
    Open(&'static str),
    Close(&'static str),
    Text(std::borrow::Cow<'a, str>),
    Break,
    Rule,
}

const TOKEN_LIMIT: usize = 4096;

pub(super) fn markdown(text: &str) -> Vec<Token<'_>> {
    let mut tokens = Vec::new();
    for event in Parser::new_ext(text, Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Start(tag) => {
                if let Some(tag) = name(tag.to_end()) {
                    tokens.push(Token::Open(tag));
                }
            }
            Event::End(tag) => {
                if let Some(tag) = name(tag) {
                    tokens.push(Token::Close(tag));
                }
            }
            Event::Code(text) => {
                tokens.extend([Token::Open("code"), Token::Text(text.into_string().into()), Token::Close("code")]);
            }
            Event::Html(text) | Event::InlineHtml(text) | Event::Text(text) => {
                tokens.push(Token::Text(text.into_string().into()));
            }
            Event::SoftBreak => tokens.push(Token::Text("\n".into())),
            Event::HardBreak => tokens.push(Token::Break),
            Event::Rule => tokens.push(Token::Rule),
            _ => {}
        }
        if tokens.len() > TOKEN_LIMIT {
            return vec![Token::Text(text.into())];
        }
    }
    tokens
}

/// The words of `tokens`, each block on lines of its own.
pub(super) fn plain(tokens: &[Token]) -> String {
    let mut plain = String::new();
    let mut ended = false;
    for token in tokens {
        match token {
            Token::Text(text) => {
                if std::mem::take(&mut ended) && !plain.is_empty() && !plain.ends_with('\n') {
                    plain.push('\n');
                }
                plain.push_str(text);
            }
            Token::Open(tag) | Token::Close(tag) => ended |= !matches!(*tag, "em" | "strong" | "s" | "code"),
            Token::Break | Token::Rule => ended = true,
        }
    }
    plain
}

/// `text` without the backslashes that Markdown, or JSON around it, puts before punctuation.
pub(super) fn without_escapes(text: &str) -> String {
    let mut next = text.chars().skip(1);
    text.chars().filter(|&c| !next.next().is_some_and(|next| c == '\\' && next.is_ascii_punctuation())).collect()
}

fn name(tag: TagEnd) -> Option<&'static str> {
    Some(match tag {
        TagEnd::Paragraph => "p",
        TagEnd::Heading(_) => "h3",
        TagEnd::BlockQuote(_) => "blockquote",
        TagEnd::CodeBlock => "pre",
        TagEnd::List(true) => "ol",
        TagEnd::List(false) => "ul",
        TagEnd::Item => "li",
        TagEnd::Emphasis => "em",
        TagEnd::Strong => "strong",
        TagEnd::Strikethrough => "s",
        // Tag::HtmlBlock contains literal text from Event::Html.
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_html_is_text_and_link_and_image_targets_are_discarded() {
        let output = serde_json::to_string(&markdown(
            "**bold** <script>alert(1)</script> [link](javascript:alert) ![alt](https://example.com/image.png)",
        ))
        .unwrap();
        assert!(output.contains(r#""kind":"open","value":"strong""#));
        assert!(output.contains("<script>"));
        assert!(output.contains("alt"));
        assert!(!output.contains("javascript:"));
        assert!(!output.contains("example.com"));
    }
}
