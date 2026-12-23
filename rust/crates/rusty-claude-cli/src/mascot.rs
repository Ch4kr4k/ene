//! The start screen's mascot: Ene (Kagerou Project), who blinks and looks
//! around. The pictures in `assets/mascot` are cut from a drawing signed
//! "karasu". Terminals that show images get the drawing; others get it in
//! coarse pixels, two to a cell (`▀`/`▄`). Full-screen mode animates it; the
//! inline view shows one frame.

use std::time::Duration;

use crate::term_image;

/// The most cells the drawing takes.
const COLS: usize = 30;
const ROWS: usize = 8;
/// Cells the coarse version takes.
const COARSE_COLS: u32 = 30;
const COARSE_ROWS: u32 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Eyes {
    Ahead,
    Left,
    Right,
    Shut,
}

/// What the eyes do, in a loop, and for how long (milliseconds).
const LOOP: [(Eyes, u64); 12] = [
    (Eyes::Ahead, 1800),
    (Eyes::Shut, 140),
    (Eyes::Ahead, 1200),
    (Eyes::Left, 900),
    (Eyes::Shut, 140),
    (Eyes::Right, 1000),
    (Eyes::Ahead, 2200),
    (Eyes::Shut, 140),
    (Eyes::Ahead, 160),
    (Eyes::Shut, 140),
    (Eyes::Ahead, 2600),
    (Eyes::Right, 700),
];

impl Eyes {
    fn png(self) -> &'static [u8] {
        match self {
            Self::Ahead => include_bytes!("../assets/mascot/ahead.png"),
            Self::Left => include_bytes!("../assets/mascot/left.png"),
            Self::Right => include_bytes!("../assets/mascot/right.png"),
            Self::Shut => include_bytes!("../assets/mascot/shut.png"),
        }
    }
}

/// One frame: the escapes that send it (empty when the terminal has it) and
/// its rows, all equally wide.
fn frame(eyes: Eyes) -> (String, Vec<String>) {
    if term_image::enabled() {
        let key = format!("ene-mascot:{eyes:?}");
        if let Ok(text) = term_image::show_unnamed(&key, eyes.png(), COLS, ROWS) {
            let (setup, rows) = term_image::placeholder_rows(&text);
            return (setup.to_string(), rows);
        }
    }
    (String::new(), coarse(eyes))
}

fn coarse(eyes: Eyes) -> Vec<String> {
    let Ok(image) = image::load_from_memory(eyes.png()) else {
        return Vec::new();
    };
    let image = image
        .resize_exact(
            COARSE_COLS,
            COARSE_ROWS * 2,
            image::imageops::FilterType::Triangle,
        )
        .to_rgba8();
    let pixel = |x, y| {
        let [r, g, b, alpha] = image.get_pixel(x, y).0;
        (alpha > 110).then_some((r, g, b))
    };
    (0..COARSE_ROWS)
        .map(|row| {
            let mut out = String::new();
            for x in 0..COARSE_COLS {
                let cell = match (pixel(x, row * 2), pixel(x, row * 2 + 1)) {
                    (None, None) => "\x1b[0m ".to_string(),
                    (Some((r, g, b)), None) => format!("\x1b[0;38;2;{r};{g};{b}m▀"),
                    (None, Some((r, g, b))) => format!("\x1b[0;38;2;{r};{g};{b}m▄"),
                    (Some((r, g, b)), Some((r2, g2, b2))) => {
                        format!("\x1b[0;38;2;{r};{g};{b};48;2;{r2};{g2};{b2}m▀")
                    }
                };
                out.push_str(&cell);
            }
            out.push_str("\x1b[0m");
            out
        })
        .collect()
}

/// The frame shown when nothing moves, with `beside` to its right, centred
/// on its height.
pub(crate) fn still(beside: &[String]) -> String {
    let (setup, rows) = frame(Eyes::Ahead);
    let above = rows.len().saturating_sub(beside.len()) / 2;
    let mut out = setup;
    for (index, row) in rows.iter().enumerate() {
        let text = index
            .checked_sub(above)
            .and_then(|line| beside.get(line))
            .map_or("", String::as_str);
        out.push_str(&format!("{row}  {text}\n"));
    }
    out
}

/// Starts the animation on the [`still`] frame that is printed next.
pub(crate) fn animate() {
    use runtime::turn_keys::screen;
    // Only a full screen can pass the pictures on to the terminal.
    if !screen::active() {
        return;
    }
    let mut setup = String::new();
    let frames = LOOP
        .iter()
        .map(|&(eyes, millis)| {
            let (send, rows) = frame(eyes);
            setup.push_str(&send);
            (rows, Duration::from_millis(millis))
        })
        .collect();
    screen::start_mascot(setup.into_bytes(), frames);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_has_the_same_size_and_differs() {
        let all = [Eyes::Ahead, Eyes::Left, Eyes::Right, Eyes::Shut];
        let frames = all.map(coarse);
        for rows in &frames {
            assert_eq!(rows.len(), COARSE_ROWS as usize);
            for row in rows {
                let cells = row.matches(['▀', '▄', ' ']).count();
                assert_eq!(cells, COARSE_COLS as usize);
            }
        }
        for (index, rows) in frames.iter().enumerate() {
            assert!(!frames[..index].contains(rows), "{:?}", all[index]);
        }
        let size = |eyes: Eyes| {
            let image = image::load_from_memory(eyes.png()).unwrap();
            (image.width(), image.height())
        };
        assert!(all.iter().all(|&eyes| size(eyes) == size(Eyes::Ahead)));
    }

    #[test]
    fn text_sits_beside_the_middle_of_the_picture() {
        let shown = still(&["one".to_string(), "two".to_string()]);
        let lines: Vec<&str> = shown.lines().collect();
        let middle = lines.len() / 2;
        assert!(lines[middle - 1].ends_with("  one"));
        assert!(lines[middle].ends_with("  two"));
    }
}
