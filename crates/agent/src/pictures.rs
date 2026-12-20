//! Wire projection for picture history, shared by attached and tool-returned pictures.
//! Adapted from the native/all-providers client in the same repository.

use oi_kit_provider_types::conversation::message::{Message, MessageContent};
use rmcp::model::ContentBlock;

const NO_PICTURE: &str = "[image omitted: this provider takes no pictures]";

pub(crate) fn without_pictures(messages: &[Message]) -> Vec<Message> {
    let mut out = messages.to_vec();
    for content in out.iter_mut().flat_map(|m| &mut m.content) {
        match content {
            MessageContent::Image(_) => *content = MessageContent::text(NO_PICTURE),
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
    out
}
