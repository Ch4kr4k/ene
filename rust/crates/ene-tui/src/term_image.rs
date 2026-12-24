//! Images in replies (`![alt](url)`) drawn inline on terminals that speak
//! the kitty graphics protocol (kitty, Ghostty).
//!
//! The image is sent once, quietly (`q=2`), as a virtual placement; it is
//! then shown by printing rows of the placeholder character U+10EEEE whose
//! foreground colour is the image id and whose first cell carries a row
//! diacritic. Being ordinary text, the placeholders also survive full-screen
//! mode, which redraws the conversation from its own copy of the cells.
//!
//! `ENE_INLINE_IMAGES=0` turns this off, `=1` forces it on.

use std::collections::HashMap;
use std::env;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat};

use crate::expand_home;
use crate::repl_commands::base64_encode;

/// The image placeholder character.
const PLACEHOLDER: char = '\u{10EEEE}';

/// Diacritics for rows 0, 1, 2, … (kitty's `rowcolumn-diacritics.txt`).
const ROW_DIACRITICS: [char; 120] = [
    '\u{0305}', '\u{030D}', '\u{030E}', '\u{0310}', '\u{0312}', '\u{033D}', '\u{033E}', '\u{033F}',
    '\u{0346}', '\u{034A}', '\u{034B}', '\u{034C}', '\u{0350}', '\u{0351}', '\u{0352}', '\u{0357}',
    '\u{035B}', '\u{0363}', '\u{0364}', '\u{0365}', '\u{0366}', '\u{0367}', '\u{0368}', '\u{0369}',
    '\u{036A}', '\u{036B}', '\u{036C}', '\u{036D}', '\u{036E}', '\u{036F}', '\u{0483}', '\u{0484}',
    '\u{0485}', '\u{0486}', '\u{0487}', '\u{0592}', '\u{0593}', '\u{0594}', '\u{0595}', '\u{0597}',
    '\u{0598}', '\u{0599}', '\u{059C}', '\u{059D}', '\u{059E}', '\u{059F}', '\u{05A0}', '\u{05A1}',
    '\u{05A8}', '\u{05A9}', '\u{05AB}', '\u{05AC}', '\u{05AF}', '\u{05C4}', '\u{0610}', '\u{0611}',
    '\u{0612}', '\u{0613}', '\u{0614}', '\u{0615}', '\u{0616}', '\u{0617}', '\u{0657}', '\u{0658}',
    '\u{0659}', '\u{065A}', '\u{065B}', '\u{065D}', '\u{065E}', '\u{06D6}', '\u{06D7}', '\u{06D8}',
    '\u{06D9}', '\u{06DA}', '\u{06DB}', '\u{06DC}', '\u{06DF}', '\u{06E0}', '\u{06E1}', '\u{06E2}',
    '\u{06E4}', '\u{06E7}', '\u{06E8}', '\u{06EB}', '\u{06EC}', '\u{0730}', '\u{0732}', '\u{0733}',
    '\u{0735}', '\u{0736}', '\u{073A}', '\u{073D}', '\u{073F}', '\u{0740}', '\u{0741}', '\u{0743}',
    '\u{0745}', '\u{0747}', '\u{0749}', '\u{074A}', '\u{07EB}', '\u{07EC}', '\u{07ED}', '\u{07EE}',
    '\u{07EF}', '\u{07F0}', '\u{07F1}', '\u{07F3}', '\u{0816}', '\u{0817}', '\u{0818}', '\u{0819}',
    '\u{081B}', '\u{081C}', '\u{081D}', '\u{081E}', '\u{081F}', '\u{0820}', '\u{0821}', '\u{0822}',
];

/// Widest an image is drawn, in columns.
const MAX_COLS: usize = 80;
/// Tallest an image is drawn in the conversation, in rows.
const MAX_ROWS: usize = 24;
const MAX_BYTES: usize = 25 * 1024 * 1024;
/// Base64 bytes per graphics escape, the protocol's limit.
const CHUNK: usize = 4096;

/// An image the terminal already holds.
#[derive(Debug, Clone, Copy)]
struct Sent {
    id: u32,
    cols: usize,
    rows: usize,
}

fn sent() -> &'static Mutex<HashMap<String, Sent>> {
    static SENT: OnceLock<Mutex<HashMap<String, Sent>>> = OnceLock::new();
    SENT.get_or_init(Mutex::default)
}

/// Where an image's bytes come from, to draw it again larger.
#[derive(Debug, Clone)]
pub enum Source {
    Url(String),
    Bytes(Arc<Vec<u8>>),
}

impl Source {
    pub fn bytes(&self) -> Result<Arc<Vec<u8>>, String> {
        match self {
            Self::Url(url) => load(url).map(Arc::new),
            Self::Bytes(bytes) => Ok(Arc::clone(bytes)),
        }
    }
}

/// Every image drawn in the conversation, by its id, with its name.
fn sources() -> &'static Mutex<HashMap<u32, (String, Source)>> {
    static SOURCES: OnceLock<Mutex<HashMap<u32, (String, Source)>>> = OnceLock::new();
    SOURCES.get_or_init(Mutex::default)
}

/// The name and source of the image whose placeholder has colour `id`.
pub fn image_source(id: u32) -> Option<(String, Source)> {
    sources()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&id)
        .cloned()
}

fn remember(key: &str, name: &str, source: impl FnOnce() -> Source) {
    sources()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(image_id(key))
        .or_insert_with(|| (name.to_string(), source()));
}

/// The image as large as `cols` by `rows` allows: the escapes that send it,
/// its placeholder rows and the columns it takes. `name` tells it apart.
pub fn enlarged(
    name: &str,
    bytes: &[u8],
    cols: usize,
    rows: usize,
) -> Result<(Vec<u8>, Vec<String>, usize), String> {
    let rows = rows.min(ROW_DIACRITICS.len());
    let key = format!("enlarged:{name}:{cols}x{rows}");
    let (text, width) = show_with(&key, cols, rows, || Ok(bytes.to_vec()))?;
    let (setup, rows) = placeholder_rows(&text);
    Ok((setup.as_bytes().to_vec(), rows, width))
}

/// Splits what shows an image into the escapes that send it (empty when the
/// terminal has it) and its placeholder rows.
pub fn placeholder_rows(text: &str) -> (&str, Vec<String>) {
    // The placeholders start with the first colour sequence.
    let at = text.find("\x1b[38;2;").unwrap_or(0);
    let (setup, image) = text.split_at(at);
    (setup, image.lines().map(str::to_string).collect())
}

/// Whether replies show images inline.
pub fn enabled() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    let supported = *SUPPORTED.get_or_init(|| match env::var("ENE_INLINE_IMAGES").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => {
            let term = env::var("TERM").unwrap_or_default();
            let program = env::var("TERM_PROGRAM").unwrap_or_default();
            // tmux would need the escapes wrapped and passthrough allowed.
            env::var_os("TMUX").is_none()
                && (term.contains("kitty")
                    || term.contains("ghostty")
                    || program.eq_ignore_ascii_case("ghostty")
                    || env::var_os("KITTY_WINDOW_ID").is_some())
        }
    });
    supported && runtime::turn_keys::stdout_is_terminal()
}

/// What shows the image at `url` at most `max_cols` wide: the escapes that
/// send it (the first time only) and the placeholder rows, one per line.
pub fn show(url: &str, max_cols: usize) -> Result<String, String> {
    let shown = show_with(url, max_cols.min(MAX_COLS), MAX_ROWS, || load(url))?;
    let name = url.rsplit('/').next().unwrap_or(url);
    remember(url, name, || Source::Url(url.to_string()));
    Ok(shown.0)
}

/// Like [`show`] for an image already in memory (a rendered diagram);
/// `key` names it (`.svg` keys are drawn as SVG).
pub fn show_bytes(key: &str, bytes: &[u8], max_cols: usize) -> Result<String, String> {
    show_bytes_within(key, bytes, max_cols, MAX_ROWS).map(|(image, _)| image)
}

/// Like [`show_bytes`], at most `max_rows` tall; also returns the columns
/// the image takes.
pub fn show_bytes_within(
    key: &str,
    bytes: &[u8],
    max_cols: usize,
    max_rows: usize,
) -> Result<(String, usize), String> {
    let shown = show_with(key, max_cols.min(MAX_COLS), max_rows.min(MAX_ROWS), || {
        Ok(bytes.to_vec())
    })?;
    remember(key, "Image", || Source::Bytes(Arc::new(bytes.to_vec())));
    Ok(shown)
}

/// Like [`show_bytes_within`] for a picture that is not part of the
/// conversation: a click does not open it.
pub fn show_unnamed(
    key: &str,
    bytes: &[u8],
    max_cols: usize,
    max_rows: usize,
) -> Result<String, String> {
    show_with(key, max_cols, max_rows, || Ok(bytes.to_vec())).map(|(image, _)| image)
}

/// Images above this are made smaller before they are sent to a model.
const UPLOAD_BYTES: usize = 3_500_000;
/// Longest side of an image made smaller, in pixels.
const UPLOAD_SIDE: u32 = 2000;

/// A large image (a 4K screenshot) as a JPEG providers accept; others, and
/// what cannot be read, are returned as they are.
pub fn shrink_for_upload(bytes: Vec<u8>) -> Vec<u8> {
    if bytes.len() <= UPLOAD_BYTES {
        return bytes;
    }
    let Ok(image) = image::load_from_memory(&bytes) else {
        return bytes;
    };
    let image = if image.width().max(image.height()) > UPLOAD_SIDE {
        image.resize(UPLOAD_SIDE, UPLOAD_SIDE, FilterType::Triangle)
    } else {
        image
    };
    let mut jpeg = Vec::new();
    match DynamicImage::ImageRgb8(image.to_rgb8())
        .write_to(&mut Cursor::new(&mut jpeg), ImageFormat::Jpeg)
    {
        Ok(()) => jpeg,
        Err(_) => bytes,
    }
}

fn show_with(
    url: &str,
    max_cols: usize,
    max_rows: usize,
    load: impl FnOnce() -> Result<Vec<u8>, String>,
) -> Result<(String, usize), String> {
    let known = sent()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(url)
        .copied();
    let mut out = String::new();
    let image = match known {
        Some(image) => image,
        None => {
            let bytes = load()?;
            let (png, cols, rows) = fit(&bytes, url, max_cols.max(1), max_rows.max(1))?;
            let image = Sent {
                id: image_id(url),
                cols,
                rows,
            };
            transmit(&mut out, &png, image);
            sent()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(url.to_string(), image);
            image
        }
    };
    let (r, g, b) = (image.id >> 16, (image.id >> 8) & 0xff, image.id & 0xff);
    for (row, diacritic) in ROW_DIACRITICS.iter().take(image.rows).enumerate() {
        if row > 0 {
            out.push('\n');
        }
        out.push_str(&format!("\x1b[38;2;{r};{g};{b}m{PLACEHOLDER}{diacritic}"));
        out.extend(std::iter::repeat_n(PLACEHOLDER, image.cols - 1));
        out.push_str("\x1b[39m");
    }
    Ok((out, image.cols))
}

/// A 24-bit id (the placeholder colour) unlikely to clash with images
/// other programs put in the same window.
fn image_id(url: &str) -> u32 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    #[allow(clippy::cast_possible_truncation)]
    let id = (hasher.finish() as u32) & 0x00ff_ffff;
    id.max(1)
}

/// Sends the PNG and creates its virtual placement of `cols` x `rows`.
fn transmit(out: &mut String, png: &[u8], image: Sent) {
    let data = base64_encode(png);
    let chunks: Vec<&str> = data
        .as_bytes()
        .chunks(CHUNK)
        .map(|chunk| std::str::from_utf8(chunk).unwrap_or_default())
        .collect();
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        if index == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,U=1,f=100,q=2,i={},c={},r={},m={more};{chunk}\x1b\\",
                image.id, image.cols, image.rows
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
        }
    }
}

/// The image's bytes, from the web or the disk.
fn load(url: &str) -> Result<Vec<u8>, String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        // A thread of its own: the blocking client must not run inside the
        // async runtime that streams the reply.
        let url = url.to_string();
        return std::thread::spawn(move || fetch(&url))
            .join()
            .unwrap_or_else(|_| Err("download failed".to_string()));
    }
    let path = url.strip_prefix("file://").unwrap_or(url);
    let path: PathBuf = expand_home(path);
    let bytes = std::fs::read(&path).map_err(|error| error.to_string())?;
    if bytes.len() > MAX_BYTES {
        return Err("larger than 25 MB".to_string());
    }
    Ok(bytes)
}

fn fetch(url: &str) -> Result<Vec<u8>, String> {
    let client = reqwest::blocking::Client::builder()
        .user_agent("Mozilla/5.0 (X11; Linux x86_64) ene")
        .timeout(Duration::from_secs(15))
        .build()
        .map_err(|error| error.to_string())?;
    let response = client.get(url).send().map_err(|error| error.to_string())?;
    if !response.status().is_success() {
        return Err(format!("HTTP {}", response.status().as_u16()));
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BYTES as u64)
    {
        return Err("larger than 25 MB".to_string());
    }
    let bytes = response.bytes().map_err(|error| error.to_string())?;
    Ok(bytes.to_vec())
}

/// Terminal cell size in pixels; a common size when the terminal won't say.
fn cell_pixels() -> (f64, f64) {
    crossterm::terminal::window_size()
        .ok()
        .filter(|size| size.width > 0 && size.height > 0 && size.columns > 0 && size.rows > 0)
        .map_or((9.0, 18.0), |size| {
            (
                f64::from(size.width) / f64::from(size.columns),
                f64::from(size.height) / f64::from(size.rows),
            )
        })
}

/// The image as a PNG scaled to fit `max_cols` by `max_rows` cells, and the
/// cells it takes.
fn fit(
    bytes: &[u8],
    url: &str,
    max_cols: usize,
    max_rows: usize,
) -> Result<(Vec<u8>, usize, usize), String> {
    let (cell_w, cell_h) = cell_pixels();
    #[allow(clippy::cast_precision_loss)]
    let (box_w, box_h) = (max_cols as f64 * cell_w, max_rows as f64 * cell_h);
    let image = if is_svg(bytes, url) {
        render_svg(bytes, box_w, box_h)?
    } else {
        let image = image::load_from_memory(bytes).map_err(|error| error.to_string())?;
        let (w, h) = (f64::from(image.width()), f64::from(image.height()));
        let scale = (box_w / w).min(box_h / h);
        if scale < 1.0 {
            let (w, h) = scaled(w, h, scale);
            image.resize_exact(w, h, FilterType::Triangle)
        } else {
            image
        }
    };
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let cols = ((w / cell_w).ceil() as usize).clamp(1, max_cols);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let rows = ((h / cell_h).ceil() as usize).clamp(1, max_rows);
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .map_err(|error| error.to_string())?;
    Ok((png, cols, rows))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn scaled(w: f64, h: f64, scale: f64) -> (u32, u32) {
    (
        ((w * scale).round() as u32).max(1),
        ((h * scale).round() as u32).max(1),
    )
}

fn is_svg(bytes: &[u8], url: &str) -> bool {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_lowercase();
    url.to_lowercase()
        .split(['?', '#'])
        .next()
        .is_some_and(|path| path.ends_with(".svg"))
        || head.trim_start().starts_with("<svg")
        || (head.trim_start().starts_with("<?xml") && head.contains("<svg"))
}

/// Draws an SVG as large as fits the box, on white: models draw dark
/// strokes and text that would vanish on a dark terminal.
fn render_svg(bytes: &[u8], box_w: f64, box_h: f64) -> Result<DynamicImage, String> {
    use resvg::{tiny_skia, usvg};
    static FONTS: OnceLock<std::sync::Arc<usvg::fontdb::Database>> = OnceLock::new();
    let fonts = FONTS.get_or_init(|| {
        let mut fonts = usvg::fontdb::Database::new();
        fonts.load_system_fonts();
        // fontdb's generic families (Arial, Times New Roman, …) are often
        // missing; point them at fonts that are installed.
        let installed = |fonts: &usvg::fontdb::Database, names: &[&str]| {
            names
                .iter()
                .find(|name| {
                    fonts
                        .faces()
                        .any(|face| face.families.iter().any(|(family, _)| family == *name))
                })
                .map(|name| (*name).to_string())
        };
        let sans = installed(
            &fonts,
            &["DejaVu Sans", "Noto Sans", "Liberation Sans", "Arial"],
        );
        let serif = installed(&fonts, &["DejaVu Serif", "Noto Serif", "Liberation Serif"]);
        let mono = installed(
            &fonts,
            &["DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono"],
        );
        if let Some(name) = sans {
            fonts.set_sans_serif_family(name);
        }
        if let Some(name) = serif {
            fonts.set_serif_family(name);
        }
        if let Some(name) = mono {
            fonts.set_monospace_family(name);
        }
        std::sync::Arc::new(fonts)
    });
    let options = usvg::Options {
        fontdb: fonts.clone(),
        // Text without a font-family is drawn sans-serif, not Times.
        font_family: "sans-serif".to_string(),
        ..usvg::Options::default()
    };
    let tree = usvg::Tree::from_data(bytes, &options).map_err(|error| error.to_string())?;
    let size = tree.size();
    let (w, h) = (f64::from(size.width()), f64::from(size.height()));
    let scale = (box_w / w).min(box_h / h);
    let (pw, ph) = scaled(w, h, scale);
    let mut pixmap = tiny_skia::Pixmap::new(pw, ph).ok_or("empty image")?;
    pixmap.fill(tiny_skia::Color::WHITE);
    #[allow(clippy::cast_possible_truncation)]
    let transform = tiny_skia::Transform::from_scale(scale as f32, scale as f32);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let rgba = image::RgbaImage::from_raw(pw, ph, pixmap.take()).ok_or("bad pixel buffer")?;
    Ok(DynamicImage::ImageRgba8(rgba))
}

#[cfg(test)]
mod tests {
    use super::{fit, is_svg, transmit, Sent, PLACEHOLDER};

    #[test]
    fn svg_is_recognised_by_name_or_content() {
        assert!(is_svg(b"", "/tmp/chart.svg"));
        assert!(is_svg(b"", "https://x/a.SVG?v=1"));
        assert!(is_svg(b"<?xml version=\"1.0\"?>\n<svg>", "x"));
        assert!(!is_svg(b"\x89PNG", "x.png"));
    }

    #[test]
    fn svg_is_rendered_to_a_png_within_the_box() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="50"><rect width="100" height="50" fill="red"/></svg>"#;
        let (png, cols, rows) = fit(svg, "a.svg", 40, super::MAX_ROWS).unwrap();
        assert!(png.starts_with(b"\x89PNG"));
        assert!((1..=40).contains(&cols));
        assert!((1..=super::MAX_ROWS).contains(&rows));
    }

    #[test]
    fn large_images_are_sent_in_chunks() {
        let mut out = String::new();
        transmit(
            &mut out,
            &[7; 10_000],
            Sent {
                id: 5,
                cols: 3,
                rows: 2,
            },
        );
        assert!(out.starts_with("\x1b_Ga=T,U=1,f=100,q=2,i=5,c=3,r=2,m=1;"));
        assert_eq!(out.matches("\x1b_G").count(), 4);
        assert!(out.ends_with("\x1b\\") && out.contains("\x1b_Gm=0;"));
        assert!(!out.contains(PLACEHOLDER));
    }
}
