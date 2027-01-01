//! Images a tool hands to the model (a screenshot, say). Tool results are
//! text, so a tool names a picture with a line `ene-image: /path.png` in its
//! output; the image is then attached to the tool result message as vision
//! input. Only the newest few are kept in the conversation: every request
//! resends them, and an old screenshot is rarely worth its tokens.

use crate::session::{ContentBlock, ConversationMessage, MessageRole};

/// Starts the output line that names an image file.
pub const TOOL_IMAGE_MARKER: &str = "ene-image: ";
/// Tool images kept in the conversation; older ones are dropped.
pub const KEEP_TOOL_IMAGES: usize = 2;
/// Larger files are not read as images.
pub const MAX_IMAGE_FILE_BYTES: u64 = 50 * 1024 * 1024;
/// Images above this are made smaller before they are sent to a model.
const SEND_BYTES: usize = 3_500_000;
/// Longest side sent as it is; Anthropic refuses longer ones.
const SEND_SIDE: u32 = 8_000;
/// Longest side of an image made smaller, in pixels.
const SMALLER_SIDE: u32 = 2_000;
/// Estimated tokens one tool result may carry, text and images together
/// (after deepseek-harness's shared spill budget): a result naming many
/// screenshots no longer sends them all. `ENE_TOOL_RESULT_MAX_CHARS`
/// (a quarter of it, in tokens) lowers it.
const DEFAULT_RESULT_TOKEN_BUDGET: usize = 25_000;
/// What an image costs when its size cannot be read: the most a provider
/// charges after scaling it down.
const MAX_IMAGE_TOKENS: usize = 1_600;

fn result_token_budget() -> usize {
    std::env::var("ENE_TOOL_RESULT_MAX_CHARS")
        .ok()
        .and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|chars| *chars > 0)
        .map_or(DEFAULT_RESULT_TOKEN_BUDGET, |chars| {
            crate::tokens::text(chars).max(MAX_IMAGE_TOKENS)
        })
}

/// Estimated tokens for an image: width × height / 750 (Anthropic's rule),
/// at most [`MAX_IMAGE_TOKENS`]; the maximum when the size is unknown.
fn image_tokens(bytes: &[u8]) -> usize {
    image_size(bytes).map_or(MAX_IMAGE_TOKENS, |(width, height)| {
        ((width * height) / 750).clamp(1, MAX_IMAGE_TOKENS)
    })
}

/// Width and height of a PNG, GIF or JPEG.
fn image_size(bytes: &[u8]) -> Option<(usize, usize)> {
    let be = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize);
    let be16 =
        |at: usize| Some(u16::from_be_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize);
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        return Some((be(16)?, be(20)?));
    }
    if bytes.starts_with(b"GIF8") {
        let le16 =
            |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?) as usize);
        return Some((le16(6)?, le16(8)?));
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut at = 2;
        while at + 9 < bytes.len() {
            if bytes[at] != 0xFF {
                at += 1;
                continue;
            }
            let marker = bytes[at + 1];
            if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
                return Some((be16(at + 7)?, be16(at + 5)?));
            }
            at += 2 + be16(at + 2)?;
        }
    }
    None
}

/// The image as providers take it, with its media type: a large one (a 4K
/// screenshot) is made smaller, a BMP becomes a PNG, others stay as they
/// are. An error for what is no image or is damaged: a provider refuses the
/// whole request for one, and every later one of the conversation too.
pub fn for_model(bytes: Vec<u8>) -> Result<(&'static str, Vec<u8>), String> {
    let sendable = media_type(&bytes);
    if sendable.is_none() && !bytes.starts_with(b"BM") {
        return Err("it is not a PNG, JPEG, GIF, WebP or BMP image".to_string());
    }
    let mut image = image::load_from_memory(&bytes)
        .map_err(|error| format!("the image is damaged or incomplete ({error})"))?;
    let side = image.width().max(image.height());
    let small = bytes.len() <= SEND_BYTES && side <= SEND_SIDE;
    if let (Some(media_type), true) = (sendable, small) {
        return Ok((media_type, bytes));
    }
    if side > SMALLER_SIDE {
        image = image.resize(
            SMALLER_SIDE,
            SMALLER_SIDE,
            image::imageops::FilterType::Triangle,
        );
    }
    let encode = |image: &image::DynamicImage, format| {
        let mut out = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut out), format)
            .map_err(|error| format!("the image could not be converted: {error}"))?;
        Ok::<_, String>(out)
    };
    // Text stays sharp in a PNG; a photo gets too large as one.
    if small {
        let png = encode(&image, image::ImageFormat::Png)?;
        if png.len() <= SEND_BYTES {
            return Ok(("image/png", png));
        }
    }
    let rgb = image::DynamicImage::ImageRgb8(image.to_rgb8());
    Ok(("image/jpeg", encode(&rgb, image::ImageFormat::Jpeg)?))
}

/// The image as a PNG of at most `pixels`, its shape kept; `None` when it is
/// that small already or cannot be read.
#[must_use]
pub fn shrunk_to(bytes: &[u8], pixels: u32) -> Option<Vec<u8>> {
    let (width, height) = image_size(bytes)?;
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let all = u64::from(width) * u64::from(height);
    if all <= u64::from(pixels) {
        return None;
    }
    let ratio = (f64::from(pixels) / f64::from(width) / f64::from(height)).sqrt();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let side = |side: u32| ((f64::from(side) * ratio) as u32).max(1);
    // Small text stays readable with this filter.
    let image = image::load_from_memory(bytes).ok()?.resize(
        side(width),
        side(height),
        image::imageops::FilterType::Lanczos3,
    );
    let mut out = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .ok()?;
    Some(out)
}

/// The image in the file at `path`, as [`for_model`] makes it.
pub fn read_for_model(path: &std::path::Path) -> Result<(&'static str, Vec<u8>), String> {
    let size = std::fs::metadata(path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_IMAGE_FILE_BYTES {
        return Err(format!(
            "it is {} MB; the limit is {} MB",
            size / 1_048_576,
            MAX_IMAGE_FILE_BYTES / 1_048_576
        ));
    }
    for_model(std::fs::read(path).map_err(|error| error.to_string())?)
}

/// Attaches the images that `message`'s tool output names.
pub fn attach_tool_images(message: &mut ConversationMessage) {
    let paths: Vec<String> = message
        .blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult { output, .. } => Some(output),
            _ => None,
        })
        .flat_map(|output| output.lines())
        .filter_map(|line| line.trim().strip_prefix(TOOL_IMAGE_MARKER))
        .map(|path| path.trim().to_string())
        .collect();
    let text_tokens: usize = message
        .blocks
        .iter()
        .map(|block| match block {
            ContentBlock::ToolResult { output, .. } => crate::tokens::text(output.len()),
            _ => 0,
        })
        .sum();
    // The first image always goes; later ones while the budget lasts.
    let mut room = result_token_budget().saturating_sub(text_tokens);
    let mut left_out = Vec::new();
    let mut unusable = Vec::new();
    for path in paths {
        let (media_type, bytes) = match read_for_model(std::path::Path::new(&path)) {
            Ok(image) => image,
            Err(why) => {
                unusable.push(format!("{path}: {why}"));
                continue;
            }
        };
        let cost = image_tokens(&bytes);
        let attached = message
            .blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::Image { .. }));
        if attached && cost > room {
            left_out.push(path);
            continue;
        }
        room = room.saturating_sub(cost);
        message.blocks.push(ContentBlock::Image {
            media_type: media_type.to_string(),
            data: base64(&bytes),
            source: path,
        });
    }
    let mut notes = String::new();
    for why in unusable {
        notes.push_str(&format!("\n[Image not attached: {why}]"));
    }
    if !left_out.is_empty() {
        notes.push_str(&format!(
            "\n[{} more image(s) not attached: over this result's size budget. To see one, \
             read it with read_file: {}]",
            left_out.len(),
            left_out.join(", ")
        ));
    }
    if let Some(ContentBlock::ToolResult { output, .. }) = message
        .blocks
        .iter_mut()
        .find(|block| matches!(block, ContentBlock::ToolResult { .. }))
    {
        output.push_str(&notes);
    }
}

/// Removes all but the newest `keep` images that tools attached.
pub fn drop_old_tool_images(messages: &mut [ConversationMessage], keep: usize) {
    let mut seen = 0;
    for message in messages.iter_mut().rev() {
        if message.role != MessageRole::Tool {
            continue;
        }
        let mut index = message.blocks.len();
        while index > 0 {
            index -= 1;
            if matches!(message.blocks[index], ContentBlock::Image { .. }) {
                seen += 1;
                if seen > keep {
                    message.blocks.remove(index);
                }
            }
        }
    }
}

pub(crate) fn media_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("image/png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("image/jpeg"),
        [b'G', b'I', b'F', b'8', ..] => Some("image/gif"),
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("image/webp"),
        _ => None,
    }
}

/// Standard or URL-safe base64, padded or not; `None` for anything else.
#[must_use]
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        }))
    };
    let clean: Vec<u8> = text
        .bytes()
        .filter(|c| !c.is_ascii_whitespace() && *c != b'=')
        .collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut acc = 0_u32;
        for (i, &c) in chunk.iter().enumerate() {
            acc |= value(c)? << (18 - 6 * i);
        }
        let bytes = acc.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

pub(crate) fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        attach_tool_images, base64, drop_old_tool_images, for_model, image_size, shrunk_to,
        TOOL_IMAGE_MARKER,
    };
    use crate::session::{ContentBlock, ConversationMessage};

    fn picture(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::DynamicImage::new_rgb8(width, height)
            .write_to(&mut std::io::Cursor::new(&mut bytes), format)
            .unwrap();
        bytes
    }

    fn png(width: u32, height: u32) -> Vec<u8> {
        picture(width, height, image::ImageFormat::Png)
    }

    #[test]
    fn images_are_made_fit_for_providers() {
        let small = png(30, 20);
        assert_eq!(for_model(small.clone()).unwrap(), ("image/png", small));
        let bmp = picture(30, 20, image::ImageFormat::Bmp);
        let (kind, bytes) = for_model(bmp).unwrap();
        assert_eq!((kind, image_size(&bytes)), ("image/png", Some((30, 20))));
        // 6 MB, and longer than any provider takes.
        let large = picture(9_000, 220, image::ImageFormat::Bmp);
        let (kind, bytes) = for_model(large).unwrap();
        assert_eq!(kind, "image/jpeg");
        assert_eq!(image_size(&bytes), Some((2_000, 49)));
    }

    #[test]
    fn an_image_is_shrunk_to_a_number_of_pixels() {
        let screens = shrunk_to(&png(3_840, 1_080), 1 << 20).unwrap();
        assert_eq!(image_size(&screens), Some((1_930, 543)));
        assert!(shrunk_to(&png(800, 600), 1 << 20).is_none());
        assert!(shrunk_to(b"no image", 1).is_none());
    }

    #[test]
    fn a_damaged_image_is_named_and_not_attached() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cut.png");
        let whole = png(300, 200);
        std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
        let output = format!("{TOOL_IMAGE_MARKER}{}", path.display());
        let mut message = ConversationMessage::tool_result("t", "read_file", output, false);
        attach_tool_images(&mut message);
        assert_eq!(images(&message), 0);
        let ContentBlock::ToolResult { output, .. } = &message.blocks[0] else {
            panic!("tool result first");
        };
        assert!(output.contains("damaged or incomplete"), "{output}");
    }

    #[test]
    fn images_over_the_results_budget_are_named_instead_of_attached() {
        let dir = std::env::temp_dir().join(format!("ene-image-budget-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let paths = (0..20)
            .map(|i| {
                let path = dir.join(format!("page{i}.png"));
                std::fs::write(&path, png(1500, 1000)).unwrap();
                path.display().to_string()
            })
            .collect::<Vec<_>>();
        assert_eq!(image_size(&png(1500, 1000)), Some((1500, 1000)));
        let output = paths
            .iter()
            .map(|path| format!("{TOOL_IMAGE_MARKER}{path}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut message = ConversationMessage::tool_result("t", "pdf", output, false);
        attach_tool_images(&mut message);
        // 25k tokens of budget, 1,600 per page: 15 attached, 5 named.
        assert_eq!(images(&message), 15);
        let ContentBlock::ToolResult { output, .. } = &message.blocks[0] else {
            panic!("tool result first");
        };
        assert!(output.contains("5 more image(s) not attached"), "{output}");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn images(message: &ConversationMessage) -> usize {
        message
            .blocks
            .iter()
            .filter(|block| matches!(block, ContentBlock::Image { .. }))
            .count()
    }

    #[test]
    fn named_images_are_attached_and_old_ones_dropped() {
        let dir = std::env::temp_dir().join(format!("ene-tool-images-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("shot.png");
        std::fs::write(&png, self::png(4, 4)).unwrap();
        let output = format!(
            "{{\"ok\":true}}\n{TOOL_IMAGE_MARKER}{}\n{TOOL_IMAGE_MARKER}/missing.png",
            png.display()
        );
        let mut messages: Vec<ConversationMessage> = (0..3)
            .map(|i| {
                let mut message =
                    ConversationMessage::tool_result(format!("t{i}"), "X11", output.clone(), false);
                attach_tool_images(&mut message);
                message
            })
            .collect();
        assert_eq!(images(&messages[0]), 1);
        drop_old_tool_images(&mut messages, 2);
        assert_eq!(
            messages.iter().map(images).collect::<Vec<_>>(),
            vec![0, 1, 1]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_matches_the_standard_alphabet() {
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"fo"), "Zm8=");
    }
}
