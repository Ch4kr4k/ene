//! Checks after a turn: images in the reply that do not load.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// The prompt for a turn started because a background job finished; the
/// notices themselves are prepended by `with_job_notices`.
/// How many times LeanGate sends type errors back before letting a turn end.
pub const LEAN_GATE_ROUNDS: usize = 2;

/// Most images in one reply that are checked.
pub const MAX_CHECKED_IMAGES: usize = 8;

/// After a turn: the reply's Markdown images that do not load (a web
/// address that fails or is not an image, a missing file), as a request to
/// the model to replace them; `None` when they all load. Models guessed
/// image addresses (a Wikimedia path with the wrong hash directory), and
/// the app showed nothing where the picture should be.
pub fn image_check(session: &runtime::Session) -> Option<String> {
    let reply = session
        .messages
        .iter()
        .rev()
        .find(|message| message.role == runtime::MessageRole::Assistant)?
        .blocks
        .iter()
        .filter_map(|block| match block {
            runtime::ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let targets = reply_image_targets(&reply)
        .into_iter()
        .take(MAX_CHECKED_IMAGES)
        .collect::<Vec<_>>();
    // All at once: one at a time took up to 15s per image.
    let problems = std::thread::scope(|scope| {
        targets
            .iter()
            .map(|target| scope.spawn(move || image_problem(target)))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|check| check.join().ok().flatten())
            .collect::<Vec<_>>()
    });
    let broken = targets
        .iter()
        .zip(problems)
        .filter_map(|(target, problem)| problem.map(|problem| format!("- {target}: {problem}")))
        .collect::<Vec<_>>();
    if broken.is_empty() {
        return None;
    }
    Some(format!(
        "<system-reminder>\nThese images in your last reply do not load, so the user sees \
         nothing there:\n{}\nDo not guess image addresses. Use an image URL that appears in a \
         page you fetched (WebFetch, or Browser `read`/`eval`), or save the image with Download \
         and show its local path. Then give the reply again with images that load; leave out \
         any you cannot find.\n</system-reminder>",
        broken.join("\n")
    ))
}

/// The targets of the Markdown images (`![alt](target)`) in `text`.
pub fn reply_image_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("![") {
        rest = &rest[start + 2..];
        let Some(close) = rest.find("](") else {
            break;
        };
        rest = &rest[close + 2..];
        // Addresses may hold balanced parentheses (Wikimedia's
        // `ZHAO_LUSI_(…)_P2.jpg`), as Markdown allows.
        let mut depth = 0_usize;
        let Some(end) = rest.char_indices().find_map(|(at, ch)| match ch {
            '(' => {
                depth += 1;
                None
            }
            ')' if depth == 0 => Some(at),
            ')' => {
                depth -= 1;
                None
            }
            _ => None,
        }) else {
            break;
        };
        // `![alt](url "title")`: the address is the first word.
        let target = rest[..end]
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_matches(['<', '>']);
        if !target.is_empty() && !targets.iter().any(|known| known == target) {
            targets.push(target.to_string());
        }
        rest = &rest[end..];
    }
    targets
}

/// Web images that loaded when checked, so a reply showing them again is
/// not fetched again.
pub static LOADED_IMAGES: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Why the image at `target` would not show, or `None` when it loads or
/// cannot be told: the same address and agent the app uses, headers only
/// (HEAD, else a one-byte GET). Only a definite failure counts: a missing
/// page (400/403/404/410) or content that is not an image. A rate limit
/// (429), a server error or a timeout says nothing about the address:
/// Wikimedia answered 429 right after the app loaded five good images, and
/// the model was sent to "fix" a picture the user could see.
pub fn image_problem(target: &str) -> Option<String> {
    if target.starts_with("http://") || target.starts_with("https://") {
        if LOADED_IMAGES
            .lock()
            .is_ok_and(|loaded| loaded.contains(target))
        {
            return None;
        }
        let client = reqwest::blocking::Client::builder()
            .user_agent("Mozilla/5.0 (X11; Linux x86_64) ene-desktop")
            .timeout(Duration::from_secs(15))
            .build()
            .ok()?;
        let mut response = client.head(target).send().ok()?;
        if matches!(response.status().as_u16(), 405 | 501) {
            response = client
                .get(target)
                .header(reqwest::header::RANGE, "bytes=0-0")
                .send()
                .ok()?;
        }
        let status = response.status().as_u16();
        if matches!(status, 400 | 403 | 404 | 410) {
            return Some(format!("HTTP {status}"));
        }
        if !response.status().is_success() {
            return None;
        }
        let kind = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if !kind.is_empty() && !kind.starts_with("image/") {
            return Some(format!("not an image (the address returns {kind})"));
        }
        if let Ok(mut loaded) = LOADED_IMAGES.lock() {
            loaded.insert(target.to_string());
        }
        return None;
    }
    if target.starts_with("data:") {
        return None;
    }
    let path = expand_home(target.strip_prefix("file://").unwrap_or(target));
    let Ok(bytes) = std::fs::read(&path) else {
        return Some("no such file".to_string());
    };
    let head = &bytes[..bytes.len().min(512)];
    let image = head.starts_with(b"\x89PNG")
        || head.starts_with(&[0xFF, 0xD8, 0xFF])
        || head.starts_with(b"GIF8")
        || (head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP"))
        || String::from_utf8_lossy(head).contains("<svg");
    (!image).then(|| "the file is not an image".to_string())
}

pub const BACKGROUND_WAKE_PROMPT: &str = "A background task you started has finished (see the \
reminder above). Continue the work it was part of; if nothing is left to do, briefly report \
the result.";
