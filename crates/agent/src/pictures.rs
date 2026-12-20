//! Wire projection for picture history, shared by attached and tool-returned pictures.
//! Adapted from the native/all-providers client in the same repository.

use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use rmcp::model::ContentBlock;

const NO_PICTURE: &str = "[image omitted: this provider takes no pictures]";

pub(crate) fn without_pictures(messages: &[Message], keep_current_attachment: bool) -> Vec<Message> {
    let current = keep_current_attachment
        .then(|| {
            let at = messages.iter().rposition(crate::news::own)?;
            (!messages[at + 1..].iter().any(|m| oi_kit_agent::operation::ends_turn(std::slice::from_ref(m))))
                .then_some(at)
        })
        .flatten();
    let mut out = messages.to_vec();
    for (index, message) in out.iter_mut().enumerate() {
        for content in &mut message.content {
            match content {
                MessageContent::Image(_) if Some(index) != current => *content = MessageContent::text(NO_PICTURE),
                MessageContent::ToolResponse(r) => {
                    for block in r.tool_result.iter_mut().flat_map(|r| &mut r.content) {
                        if matches!(block, ContentBlock::Image(_)) {
                            *block = ContentBlock::text(NO_PICTURE);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_vision_keeps_current_explicit_attachments_only() {
        let submitted = |image: &str| {
            let mut message = Message::user().with_image(image.to_owned(), "image/png".to_owned());
            message.metadata.set_operation_note("background", "own", serde_json::json!(true));
            message
        };
        let history = [submitted("old"), Message::assistant().with_text("done"), submitted("current")];
        let projected = without_pictures(&history, true);
        assert_eq!(projected[0].as_concat_text(), NO_PICTURE);
        assert!(matches!(&projected[2].content[0], MessageContent::Image(_)));
    }
}
