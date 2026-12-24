//! Syntax colours that match Claude Code's: code blocks in the terminal's
//! own palette, diffs in Monokai. (syntect bundles neither.)

use std::str::FromStr;
use std::sync::OnceLock;

use syntect::highlighting::{
    Color, FontStyle, ScopeSelectors, Style, StyleModifier, Theme, ThemeItem, ThemeSettings,
};

/// A colour whose alpha is this names an SGR code in its red part.
const SGR: u8 = 1;
/// A colour whose alpha is this is the terminal's own text colour.
const PLAIN: u8 = 0;

const fn sgr(code: u8) -> Color {
    Color {
        r: code,
        g: 0,
        b: 0,
        a: SGR,
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color { r, g, b, a: 255 }
}

fn theme(foreground: Color, rules: &[(&str, Color)]) -> Theme {
    Theme {
        settings: ThemeSettings {
            foreground: Some(foreground),
            ..ThemeSettings::default()
        },
        scopes: rules
            .iter()
            .filter_map(|(scopes, color)| {
                Some(ThemeItem {
                    scope: ScopeSelectors::from_str(scopes).ok()?,
                    style: StyleModifier {
                        foreground: Some(*color),
                        background: None,
                        font_style: Some(FontStyle::empty()),
                    },
                })
            })
            .collect(),
        ..Theme::default()
    }
}

/// Code blocks on a dark background: the 16 terminal colours.
pub(crate) fn terminal_palette() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        theme(
            Color {
                r: 0,
                g: 0,
                b: 0,
                a: PLAIN,
            },
            &[
                ("keyword, storage, constant.language", sgr(94)),
                ("keyword.operator, storage.type.function.arrow", sgr(39)),
                ("entity.name.function, support.function", sgr(33)),
                (
                    "support.function.builtin, support.type, support.class",
                    sgr(36),
                ),
                (
                    "entity.name.class, entity.name.type, entity.name.tag",
                    sgr(94),
                ),
                ("entity.other.attribute-name", sgr(36)),
                ("string, punctuation.definition.string", sgr(31)),
                ("source.python string source.python.embedded", sgr(39)),
                ("constant.numeric", sgr(32)),
                ("comment, punctuation.definition.comment", sgr(32)),
            ],
        )
    })
}

/// Diffs and files on a dark background.
pub(crate) fn monokai() -> &'static Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    THEME.get_or_init(|| {
        theme(
            rgb(248, 248, 242),
            &[
                ("keyword, storage", rgb(250, 70, 135)),
                (
                    "storage.type.function, storage.type.class",
                    rgb(102, 217, 239),
                ),
                (
                    "entity.name, support.function, variable.function",
                    rgb(166, 226, 46),
                ),
                ("support.type, support.class", rgb(102, 217, 239)),
                ("entity.other.attribute-name", rgb(166, 226, 46)),
                ("entity.name.tag", rgb(250, 70, 135)),
                ("variable.parameter", rgb(253, 151, 31)),
                ("string, punctuation.definition.string", rgb(230, 219, 116)),
                ("constant", rgb(200, 150, 255)),
                ("comment, punctuation.definition.comment", rgb(117, 113, 94)),
            ],
        )
    })
}

/// Highlighted pieces of a line as terminal text; the line's newline, if it
/// has one, stays last.
pub(crate) fn terminal_text(pieces: &[(Style, &str)]) -> String {
    let mut out = String::new();
    let mut current = String::new();
    for (style, text) in pieces {
        let color = style.foreground;
        let wanted = match color.a {
            PLAIN => "\x1b[39m".to_string(),
            SGR => format!("\x1b[{}m", color.r),
            _ => format!("\x1b[38;2;{};{};{}m", color.r, color.g, color.b),
        };
        if wanted != current {
            out.push_str(&wanted);
            current = wanted;
        }
        out.push_str(text);
    }
    out
}

#[cfg(test)]
mod tests {
    use syntect::easy::HighlightLines;
    use syntect::parsing::SyntaxSet;

    #[test]
    fn code_uses_the_terminals_own_colours() {
        let set = SyntaxSet::load_defaults_newlines();
        let syntax = set.find_syntax_by_token("python").expect("python");
        let mut lines = HighlightLines::new(syntax, super::terminal_palette());
        let pieces = lines
            .highlight_line("def greet(name):  # hi\n", &set)
            .expect("highlighted");
        let text = super::terminal_text(&pieces);
        assert!(text.contains("\x1b[94mdef"), "{text:?}");
        assert!(text.contains("\x1b[33mgreet"), "{text:?}");
        assert!(text.contains("\x1b[32m# hi"), "{text:?}");
    }
}
