//! Token estimates, for what a provider has not counted (yet). Every
//! estimate in ene is made here, so that they agree with each other.
//!
//! Which one to use depends on what a wrong guess costs: [`text`] is about
//! right for prose and is what sizes are shown and compared in; [`dense`]
//! is on the safe side for code, listings and logs, for deciding whether
//! something still fits.

use crate::session::{ContentBlock, ConversationMessage};

/// An attached image. Providers charge by its size in pixels, after scaling
/// it down; the length of its (base64) data says nothing.
pub const IMAGE: usize = 1_500;

const TEXT_BYTES: usize = 4;
/// Characters a token in [`dense`] text.
pub const DENSE_CHARS: usize = 3;

/// Tokens in `bytes` bytes of ordinary text.
#[must_use]
pub const fn text(bytes: usize) -> usize {
    bytes / TEXT_BYTES
}

/// Tokens in `chars` characters of code or tool output, rather too many
/// than too few.
#[must_use]
pub const fn dense(chars: usize) -> usize {
    chars / DENSE_CHARS
}

/// Tokens a message of the session takes in a request.
#[must_use]
pub fn message(message: &ConversationMessage) -> usize {
    message.blocks.iter().map(block).sum()
}

fn block(block: &ContentBlock) -> usize {
    match block {
        ContentBlock::Text { text: content } => text(content.len()) + 1,
        ContentBlock::ToolUse { name, input, .. } => text(name.len() + input.len()) + 1,
        ContentBlock::ToolResult {
            tool_name, output, ..
        } => text(tool_name.len() + output.len()) + 1,
        ContentBlock::Thinking {
            thinking,
            signature,
        } => text(thinking.len()) + signature.as_ref().map_or(0, |value| text(value.len()) + 1),
        ContentBlock::Image { .. } => IMAGE,
    }
}
