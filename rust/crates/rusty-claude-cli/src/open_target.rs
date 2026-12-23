//! What a click in the conversation opens: a link in the browser, a file
//! beside the conversation at its line, an inline image enlarged.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

use runtime::turn_keys::screen::{self, Target, ViewerContent};

use crate::{diff_view, term_image};

/// Larger files are left to an editor.
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
/// Rows of the file shown above the line that was asked for.
const LINES_ABOVE: usize = 4;

/// Opens `target`; what goes wrong is shown in the bottom row. Runs on a
/// thread of its own (see `screen::set_open_handler`).
pub(crate) fn open(target: Target) {
    let opened = match target {
        Target::Link(url) => open_in_browser(&url),
        Target::File(path, line) => open_file(&path, line),
        Target::Button(action) => {
            crate::panes::clicked(&action);
            Ok(())
        }
        Target::Image(id) => enlarge(term_image::image_source(id)),
    };
    if let Err(error) = opened {
        screen::show_notice(&error);
    }
}

pub(crate) fn open_in_browser(url: &str) -> Result<(), String> {
    // Only addresses: anything else could be a program or a local file.
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("Not opened: {url}"));
    }
    let program = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer.exe"
    } else {
        "xdg-open"
    };
    let status = Command::new(program)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match status {
        Ok(status) if status.success() => {
            screen::show_notice("Opened in the browser");
            Ok(())
        }
        _ => Err(format!("Could not open {url}")),
    }
}

/// The path as the user knows it: relative to the working directory, or
/// from `~`.
fn display_path(path: &Path) -> String {
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if let Some(relative) = std::env::current_dir()
        .ok()
        .and_then(|cwd| std::fs::canonicalize(cwd).ok())
        .and_then(|cwd| full.strip_prefix(cwd).ok().map(Path::to_path_buf))
    {
        return relative.display().to_string();
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.and_then(|home| full.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(relative) => format!("~/{}", relative.display()),
        None => full.display().to_string(),
    }
}

fn is_picture(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            matches!(
                extension.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg"
            )
        })
}

fn open_file(path: &Path, line: Option<usize>) -> Result<(), String> {
    let name = display_path(path);
    if is_picture(path) && term_image::enabled() {
        return enlarge(Some((
            name,
            term_image::Source::Url(path.display().to_string()),
        )));
    }
    let size = std::fs::metadata(path)
        .map_err(|error| format!("{name}: {error}"))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(format!("{name} is larger than 4 MB"));
    }
    let bytes = std::fs::read(path).map_err(|error| format!("{name}: {error}"))?;
    if bytes.contains(&0) {
        return Err(format!("{name} is a binary file"));
    }
    let text = Arc::new(String::from_utf8_lossy(&bytes).into_owned());
    let code_path = name.clone();
    let draw = move |width: usize| diff_view::file_rows(&text, &code_path, width, line);
    let top = |rows: &[(usize, String)]| {
        line.and_then(|line| rows.iter().position(|(number, _)| *number == line))
            .unwrap_or(0)
            .saturating_sub(LINES_ABOVE)
    };
    let only_rows = |rows: Vec<(usize, String)>| rows.into_iter().map(|(_, row)| row).collect();
    let title = line.map_or_else(|| name.clone(), |line| format!("{name}:{line}"));
    if screen::file_panel_fits() {
        // Its width is only known once it is open; the conversation is at
        // least as wide, so this never starts below the line.
        let cols = crossterm::terminal::size().map_or(120, |(cols, _)| usize::from(cols));
        let top = top(&draw(screen::side_panel_width().unwrap_or(cols * 2 / 5)));
        screen::open_file_panel(&title, top, Arc::new(move |width| only_rows(draw(width))));
    } else {
        let cols = crossterm::terminal::size().map_or(80, |(cols, _)| usize::from(cols));
        let top = top(&draw(cols));
        screen::open_viewer(
            &title,
            top,
            Arc::new(move |cols, _| ViewerContent {
                setup: Vec::new(),
                rows: only_rows(draw(cols)),
            }),
        );
    }
    Ok(())
}

fn enlarge(image: Option<(String, term_image::Source)>) -> Result<(), String> {
    let (title, source) = image.ok_or("This image is no longer in memory")?;
    let bytes = source
        .bytes()
        .map_err(|error| format!("Image not shown: {error}"))?;
    screen::open_viewer(
        &title,
        0,
        Arc::new(move |cols, rows| {
            match term_image::enlarged(&title_key(&bytes), &bytes, cols, rows) {
                Ok((setup, image, width)) => {
                    let left = " ".repeat(cols.saturating_sub(width) / 2);
                    ViewerContent {
                        setup,
                        rows: image.iter().map(|row| format!("{left}{row}")).collect(),
                    }
                }
                Err(error) => ViewerContent {
                    setup: Vec::new(),
                    rows: vec![format!(" Image not shown: {error}")],
                },
            }
        }),
    );
    Ok(())
}

/// Names an enlarged image by its content.
fn title_key(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::{is_picture, open_in_browser};
    use std::path::Path;

    #[test]
    fn only_web_addresses_reach_the_browser() {
        assert!(open_in_browser("file:///etc/passwd").is_err());
        assert!(open_in_browser("--help").is_err());
    }

    #[test]
    fn pictures_are_told_by_their_extension() {
        assert!(is_picture(Path::new("a/Shot.PNG")));
        assert!(!is_picture(Path::new("a/shot.rs")));
    }
}
