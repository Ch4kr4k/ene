//! Images pasted into the prompt, like Claude Code's: Ctrl+V (or pasting or
//! dropping an image file's path) puts an `[Image #1]` token in the text.
//!
//! The images are kept here by number, for the prompt and for text typed
//! while a reply is running. A message sent with a token in it takes the
//! image along ([`blocks_in`]); deleting the token leaves it out. Where the
//! terminal draws images (see [`crate::term_image`]) one pops up over the input
//! box while the cursor is on its token, and a sent message shows its images.

use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use runtime::ContentBlock;

use crate::expand_home;
use crate::repl_commands::{clipboard_image, clipboard_text, image_block};
use crate::term_image;
use crate::turn_keys::Pasted;

pub(crate) const TOKEN_START: &str = crate::turn_keys::IMAGE_TOKEN_START;

/// Images kept for reuse from the history; the oldest go first.
const MAX_KEPT: usize = 20;
/// Largest image in the popup over the input box, in cells.
const PREVIEW_COLS: usize = 40;
const PREVIEW_ROWS: usize = 10;
/// Largest image under a sent message, in cells.
const MESSAGE_COLS: usize = 58;
const MESSAGE_ROWS: usize = 10;
/// Blank columns before the images of a sent message.
const MESSAGE_INDENT: usize = 2;
/// Columns a frame adds: its sides and a blank beside each.
const FRAME_COLS: usize = 4;

/// Files that count as an image when their path is pasted.
const EXTENSIONS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

struct PromptImage {
    number: usize,
    block: ContentBlock,
    bytes: Vec<u8>,
    /// Names its picture in the terminal, which keeps the first one drawn
    /// under a name.
    picture: String,
}

#[derive(Default)]
struct Store {
    last_number: usize,
    images: Vec<PromptImage>,
    /// Images kept so far, over all sessions.
    count: usize,
}

impl Store {
    fn keep(&mut self, number: usize, block: ContentBlock, bytes: Vec<u8>) {
        self.count += 1;
        self.last_number = self.last_number.max(number);
        self.images.push(PromptImage {
            number,
            block,
            bytes,
            picture: format!("prompt-image-{}", self.count),
        });
        if self.images.len() > MAX_KEPT {
            self.images.remove(0);
        }
    }
}

static STORE: Mutex<Store> = Mutex::new(Store {
    last_number: 0,
    images: Vec::new(),
    count: 0,
});

fn token(number: usize) -> String {
    format!("{TOKEN_START}{number}]")
}

/// Keeps an image and returns the token that stands for it.
pub(crate) fn attach(bytes: Vec<u8>, source: &str) -> Result<String, String> {
    let mut store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    let number = store.last_number + 1;
    let block = image_block(&bytes, &format!("Image #{number}, {source}"))?;
    store.keep(number, block, bytes);
    Ok(token(number))
}

/// Takes over the images of a resumed session's messages, so that their
/// tokens stand for them again; the ones kept before were another session's.
pub(crate) fn restore<'a>(blocks: impl Iterator<Item = &'a ContentBlock>) {
    let mut store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    store.images.clear();
    store.last_number = 0;
    for block in blocks {
        let ContentBlock::Image { data, source, .. } = block else {
            continue;
        };
        // `Image #3, clipboard`, see `attach`.
        let number = source
            .strip_prefix("Image #")
            .and_then(|rest| rest.split_once(','))
            .and_then(|(number, _)| number.parse().ok());
        if let Some((number, bytes)) = number.zip(runtime::tool_images::base64_decode(data)) {
            store.keep(number, block.clone(), bytes);
        }
    }
}

/// The clipboard's image as a token; `None` when it holds no image.
pub(crate) fn attach_clipboard() -> Option<Result<String, String>> {
    let bytes = clipboard_image().ok()?;
    Some(attach(bytes, "clipboard"))
}

/// A paste while a reply is running (on the key watcher's thread): `text`
/// from the terminal, or the clipboard with `None` (Ctrl+V, or a terminal
/// that pastes nothing for an image). Like the prompt's paste.
pub(crate) fn paste_during_turn(text: Option<&str>) -> Result<Pasted, String> {
    let image = match text {
        Some(text) => attach_pasted_path(text),
        None => match clipboard_image() {
            Ok(bytes) => Some(attach(bytes, "clipboard")),
            Err(error) => {
                return clipboard_text()
                    .map(Pasted::Text)
                    .ok_or_else(|| format!("Nothing pasted: {error}"));
            }
        },
    };
    match image {
        Some(Ok(token)) => Ok(Pasted::Image(token)),
        Some(Err(error)) => Err(format!("Image not attached: {error}")),
        None => Ok(Pasted::Text(text.unwrap_or_default().to_string())),
    }
}

/// The token for pasted text that is just the path of an image file, which
/// is what terminals paste for a dropped file.
pub(crate) fn attach_pasted_path(text: &str) -> Option<Result<String, String>> {
    let path = pasted_image_path(text)?;
    let bytes = std::fs::read(&path).ok()?;
    Some(attach(bytes, &path.display().to_string()))
}

fn pasted_image_path(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    if text.is_empty() || text.contains('\n') {
        return None;
    }
    let path = if let Some(url) = text.strip_prefix("file://") {
        percent_decode(url)?
    } else {
        unquote(text)
    };
    if !path.starts_with('/') && !path.starts_with("~/") {
        return None;
    }
    let path = expand_home(&path);
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    (EXTENSIONS.contains(&extension.as_str()) && path.is_file()).then_some(path)
}

/// Undoes the shell quoting terminals put around a dropped path.
fn unquote(text: &str) -> String {
    for quote in ['\'', '"'] {
        if let Some(inner) = text
            .strip_prefix(quote)
            .and_then(|rest| rest.strip_suffix(quote))
        {
            return inner.to_string();
        }
    }
    let mut out = String::new();
    let mut chars = text.chars();
    while let Some(ch) = chars.next() {
        out.push(if ch == '\\' {
            chars.next().unwrap_or(ch)
        } else {
            ch
        });
    }
    out
}

fn percent_decode(text: &str) -> Option<String> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            out.push(u8::try_from(high * 16 + low).ok()?);
        } else {
            out.push(byte);
        }
    }
    String::from_utf8(out).ok()
}

/// The image numbers in `text`, in order, each once.
fn numbers_in(text: &str) -> Vec<usize> {
    let mut numbers = Vec::new();
    for part in text.split(TOKEN_START).skip(1) {
        let number = part
            .split_once(']')
            .and_then(|(number, _)| number.parse().ok());
        if let Some(number) = number.filter(|number| !numbers.contains(number)) {
            numbers.push(number);
        }
    }
    numbers
}

/// The images the tokens in `text` stand for, to send with it.
pub(crate) fn blocks_in(text: &str) -> Vec<ContentBlock> {
    let numbers = numbers_in(text);
    let store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    numbers
        .iter()
        .filter_map(|number| store.images.iter().find(|image| image.number == *number))
        .map(|image| image.block.clone())
        .collect()
}

/// `text` without image tokens, for the history file: in a later session the
/// same number is another image.
pub(crate) fn without_tokens(text: &str) -> String {
    let mut out = text.to_string();
    for number in numbers_in(text) {
        out = out.replace(&token(number), "");
    }
    out.trim().to_string()
}

/// The number of the image whose token the cursor (before `buf[pos]`) is on
/// or right behind, the space that a paste adds included.
pub(crate) fn number_at(buf: &[char], pos: usize) -> Option<usize> {
    let start_mark: Vec<char> = TOKEN_START.chars().collect();
    (0..=pos.min(buf.len())).rev().find_map(|start| {
        let digits = buf[start..].strip_prefix(start_mark.as_slice())?;
        let length = digits.iter().position(|ch| *ch == ']')?;
        let number = digits[..length].iter().collect::<String>().parse().ok()?;
        let end = start + start_mark.len() + length + 1;
        let end = end + usize::from(buf.get(end) == Some(&' '));
        (pos <= end).then_some(number)
    })
}

const BORDER: &str = "\x1b[38;5;250m";

/// `rows`, each `cols` wide, in a rounded frame.
fn framed(rows: &[String], cols: usize) -> Vec<String> {
    let rule = "─".repeat(cols + 2);
    let mut out = vec![format!("{BORDER}╭{rule}╮\x1b[0m")];
    out.extend(
        rows.iter()
            .map(|row| format!("{BORDER}│\x1b[0m {row} {BORDER}│\x1b[0m")),
    );
    out.push(format!("{BORDER}╰{rule}╯\x1b[0m"));
    out
}

/// The popup that shows image `number` while the cursor is on its token;
/// `None` when it is gone or the terminal cannot draw it.
pub(crate) fn popup(number: usize, width: usize) -> Option<crate::turn_keys::screen::Popup> {
    if !term_image::enabled() || width < 20 {
        return None;
    }
    let store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    let image = store.images.iter().find(|image| image.number == number)?;
    let (setup, rows, cols) = term_image::enlarged(
        &image.picture,
        &image.bytes,
        PREVIEW_COLS.min(width - FRAME_COLS),
        PREVIEW_ROWS,
    )
    .ok()?;
    Some(crate::turn_keys::screen::Popup {
        setup,
        rows: framed(&rows, cols),
        cols: cols + FRAME_COLS,
    })
}

/// The popup for text typed while a reply is running.
pub(crate) fn popup_during_turn(
    text: &str,
    cursor: usize,
    width: usize,
) -> Option<crate::turn_keys::screen::Popup> {
    let chars: Vec<char> = text.chars().collect();
    popup(number_at(&chars, cursor)?, width)
}

/// The images in a sent message, one below the other: `⎿ [Image #1]`, then
/// the image in a frame where the terminal can draw it.
pub(crate) fn message_rows(text: &str, width: usize) -> Vec<String> {
    if !text.contains(TOKEN_START) {
        return Vec::new();
    }
    let store = STORE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut out = Vec::new();
    for number in numbers_in(text) {
        let Some(image) = store.images.iter().find(|image| image.number == number) else {
            continue;
        };
        out.push(format!(
            "  {}⎿ {}\x1b[0m",
            crate::turn_keys::DIM_SGR,
            token(number)
        ));
        let room = width.saturating_sub(MESSAGE_INDENT + FRAME_COLS + 1);
        if room == 0 || !term_image::enabled() {
            continue;
        }
        // Every image keeps the size it was first drawn with.
        let Ok((picture, cols)) = term_image::show_bytes_within(
            &image.picture,
            &image.bytes,
            MESSAGE_COLS.min(room),
            MESSAGE_ROWS,
        ) else {
            continue;
        };
        let (setup, rows) = term_image::placeholder_rows(&picture);
        let mut boxed = framed(&rows, cols);
        boxed[0].insert_str(0, setup);
        out.extend(
            boxed
                .into_iter()
                .map(|row| format!("{}{row}", " ".repeat(MESSAGE_INDENT))),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(4, 4)
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn only_images_whose_token_is_in_the_text_are_sent() {
        let first = attach(png(), "clipboard").unwrap();
        let second = attach(png(), "clipboard").unwrap();
        assert_ne!(first, second);
        assert_eq!(blocks_in(&format!("compare {second} and {first}")).len(), 2);
        assert_eq!(blocks_in(&format!("{first} again {first}")).len(), 1);
        assert!(blocks_in("no images, [Image #x] or [Image #999999]").is_empty());
        assert_eq!(without_tokens(&format!("what is {first}")), "what is");
        assert!(attach(b"text".to_vec(), "clipboard").is_err());
    }

    #[test]
    fn a_pasted_image_path_is_recognised() {
        let dir = std::env::temp_dir().join(format!("ene-prompt-images-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("my shot.png");
        std::fs::write(&file, png()).unwrap();
        let path = file.display().to_string();
        for pasted in [
            path.clone(),
            format!("'{path}'"),
            path.replace(' ', "\\ "),
            format!("file://{}\n", path.replace(' ', "%20")),
        ] {
            assert_eq!(pasted_image_path(&pasted), Some(file.clone()), "{pasted}");
        }
        assert_eq!(pasted_image_path("my shot.png"), None);
        assert_eq!(pasted_image_path(&format!("look at {path}")), None);
        assert_eq!(pasted_image_path("/no/such/file.png"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_cursor_finds_the_token_it_is_on() {
        let buf: Vec<char> = "see [Image #12] ok [Image #3]".chars().collect();
        assert_eq!(number_at(&buf, 3), None);
        assert_eq!(number_at(&buf, 4), Some(12));
        assert_eq!(number_at(&buf, 9), Some(12));
        // Right behind it, and behind the space a paste adds.
        assert_eq!(number_at(&buf, 15), Some(12));
        assert_eq!(number_at(&buf, 16), Some(12));
        assert_eq!(number_at(&buf, 17), None);
        assert_eq!(number_at(&buf, buf.len()), Some(3));
        assert_eq!(number_at(&[], 0), None);
    }

    #[test]
    fn a_sent_message_names_each_image_below_it() {
        let first = attach(png(), "clipboard").unwrap();
        let second = attach(png(), "clipboard").unwrap();
        // Tests have no terminal, so only the names are printed.
        let rows = message_rows(&format!("{first} and {second}"), 80);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains(&format!("⎿ {first}")));
        assert!(rows[1].contains(&format!("⎿ {second}")));
        assert!(message_rows("no images", 80).is_empty());
    }

    #[test]
    fn frames_fit_their_rows() {
        let boxed = framed(&["ab".to_string()], 2);
        assert_eq!(boxed.len(), 3);
        assert!(boxed[0].contains("╭────╮") && boxed[2].contains("╰────╯"));
        assert!(boxed[1].contains(" ab "));
    }
}
