//! Replies as HTML: Markdown (tables, task lists, strikethrough, footnotes)
//! rendered on the server, so the page needs no script libraries and works
//! offline. Code blocks are syntax highlighted with syntect (CSS classes,
//! Solarized dark and light, see [`highlight_css`]); ```mermaid blocks become
//! diagrams (an `<img>` of the SVG, so nothing in it can run); images and
//! links to local files go through `/api/file`.
//!
//! The model's text is untrusted: raw HTML in it is shown as text, and links
//! keep only http, https, mailto and in-page targets.

use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

use base64::Engine as _;
use pulldown_cmark::{html, CodeBlockKind, CowStr, Event, Options, Parser, Tag, TagEnd};
use syntect::highlighting::ThemeSet;
use syntect::html::{css_for_theme_with_class_style, ClassStyle, ClassedHTMLGenerator};
use syntect::parsing::SyntaxSet;
use syntect::util::LinesWithEndings;

const CLASS_STYLE: ClassStyle = ClassStyle::SpacedPrefixed { prefix: "hl-" };
/// Code longer than this is shown without colors: syntect gets slow.
const HIGHLIGHT_LIMIT: usize = 200_000;
const CACHE_LIMIT: usize = 400;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);

/// Highlighted code blocks and drawn diagrams, by content: a streaming reply
/// is rendered again on every update, and only its last block changes.
static CODE_CACHE: LazyLock<Mutex<HashMap<u64, String>>> = LazyLock::new(Mutex::default);
/// A diagram's SVG in the dark and the light theme, or why it was not drawn.
type Diagram = Result<(String, String), String>;
static DIAGRAM_CACHE: LazyLock<Mutex<HashMap<u64, Diagram>>> = LazyLock::new(Mutex::default);

fn key_of(parts: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    parts.hash(&mut hasher);
    hasher.finish()
}

fn cached<V: Clone>(cache: &Mutex<HashMap<u64, V>>, key: u64, make: impl FnOnce() -> V) -> V {
    if let Some(value) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return value.clone();
    }
    let value = make();
    let mut cache = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.len() > CACHE_LIMIT {
        cache.clear();
    }
    cache.insert(key, value.clone());
    value
}

/// Escapes text for HTML content and attribute values.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Percent-encodes a query value.
fn encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// The page URL that shows a local file.
#[must_use]
pub fn file_url(path: &Path) -> String {
    format!("/api/file?path={}", encode_query(&path.to_string_lossy()))
}

/// A local path from a reply, made absolute: `~/x` from home, a relative
/// one from the chat's folder.
fn local_path(target: &str, base: &Path) -> PathBuf {
    let target = target.strip_prefix("file://").unwrap_or(target);
    if target == "~" || target.starts_with("~/") || Path::new(target).is_absolute() {
        claw_desktop::expand_path(target)
    } else {
        base.join(target)
    }
}

fn has_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

/// Where a link in a reply may point.
fn link_target(url: &str, base: &Path) -> String {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with('#')
    {
        url.trim().to_string()
    } else if lower.starts_with("file://") || (!has_scheme(&lower) && !lower.is_empty()) {
        file_url(&local_path(url.trim(), base))
    } else {
        // javascript:, data:, vbscript: and anything else unknown.
        "#".to_string()
    }
}

/// Where an image in a reply is loaded from.
fn image_source(url: &str, base: &Path) -> String {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        url.trim().to_string()
    } else if lower.starts_with("data:image/") {
        // In an <img>, even an SVG cannot run anything.
        url.trim().to_string()
    } else if lower.starts_with("file://") || (!has_scheme(&lower) && !lower.is_empty()) {
        file_url(&local_path(url.trim(), base))
    } else {
        String::new()
    }
}

fn is_mermaid(language: &str) -> bool {
    matches!(language.to_ascii_lowercase().as_str(), "mermaid" | "mmd")
}

/// Syntax-highlighted HTML for a code block's contents (no `<pre>`).
#[must_use]
pub fn highlight(language: &str, code: &str) -> String {
    cached(&CODE_CACHE, key_of(("code", language, code)), || {
        highlight_uncached(language, code)
    })
}

fn find_syntax(language: &str) -> Option<&'static syntect::parsing::SyntaxReference> {
    let language = language.trim().to_ascii_lowercase();
    if language.is_empty() {
        return None;
    }
    let alias = match language.as_str() {
        "ts" | "typescript" | "tsx" | "jsx" | "mjs" | "cjs" => "js",
        "shell" | "zsh" | "console" | "shellsession" => "bash",
        "py3" | "python3" => "py",
        "c++" | "hpp" | "cc" => "cpp",
        "yml" => "yaml",
        "dockerfile" => "bash",
        "toml" | "ini" | "conf" => "ini",
        other => other,
    };
    SYNTAXES
        .find_syntax_by_token(alias)
        .or_else(|| SYNTAXES.find_syntax_by_extension(alias))
}

fn highlight_uncached(language: &str, code: &str) -> String {
    let Some(syntax) = find_syntax(language).filter(|_| code.len() <= HIGHLIGHT_LIMIT) else {
        return escape(code);
    };
    let mut generator = ClassedHTMLGenerator::new_with_class_style(syntax, &SYNTAXES, CLASS_STYLE);
    for line in LinesWithEndings::from(code) {
        if generator
            .parse_html_for_line_which_includes_newline(line)
            .is_err()
        {
            return escape(code);
        }
    }
    generator.finalize()
}

/// The stylesheet for highlighted code: Solarized dark under `body.dark`,
/// Solarized light under `body.light`.
#[must_use]
pub fn highlight_css() -> String {
    let themes = ThemeSet::load_defaults().themes;
    let mut css = String::new();
    for (scope, name) in [
        ("body.dark", "Solarized (dark)"),
        ("body.light", "Solarized (light)"),
    ] {
        if let Some(theme) = themes.get(name) {
            if let Ok(rules) = css_for_theme_with_class_style(theme, CLASS_STYLE) {
                css.push_str(&scope_css(&rules, scope));
            }
        }
    }
    css
}

/// Puts every selector of `css` under `scope`.
fn scope_css(css: &str, scope: &str) -> String {
    let mut without_comments = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        without_comments.push_str(&rest[..start]);
        rest = rest[start..]
            .find("*/")
            .map_or("", |end| &rest[start + end + 2..]);
    }
    without_comments.push_str(rest);
    let mut out = String::new();
    for rule in without_comments.split('}') {
        let Some((selectors, body)) = rule.split_once('{') else {
            continue;
        };
        let scoped: Vec<String> = selectors
            .split(',')
            .map(str::trim)
            .filter(|selector| !selector.is_empty())
            .map(|selector| format!("{scope} {selector}"))
            .collect();
        if !scoped.is_empty() {
            let _ = writeln!(out, "{} {{{}}}", scoped.join(", "), body);
        }
    }
    out
}

/// A mermaid diagram as SVG in the dark and the light theme, or why not.
fn diagram(code: &str) -> Diagram {
    cached(&DIAGRAM_CACHE, key_of(("mermaid", code)), || {
        let draw = |theme: mermaid_rs_renderer::Theme| {
            let code = code.to_string();
            // The renderer is young; a panic on odd input must not take the
            // server down.
            std::panic::catch_unwind(move || {
                let options = mermaid_rs_renderer::RenderOptions {
                    theme,
                    ..mermaid_rs_renderer::RenderOptions::default()
                };
                mermaid_rs_renderer::render_with_options(&code, options).map_err(|error| {
                    error
                        .to_string()
                        .lines()
                        .next()
                        .unwrap_or_default()
                        .to_string()
                })
            })
            .unwrap_or_else(|_| Err("the diagram could not be drawn".to_string()))
        };
        Ok((
            draw(mermaid_rs_renderer::Theme::dark())?,
            draw(mermaid_rs_renderer::Theme::modern())?,
        ))
    })
}

fn svg_data_url(svg: &str) -> String {
    format!(
        "data:image/svg+xml;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(svg.as_bytes())
    )
}

fn code_block_html(language: &str, code: &str, open: bool) -> String {
    let label = if language.is_empty() {
        "text"
    } else {
        language
    };
    let mut note = String::new();
    if is_mermaid(language) && !open {
        match diagram(code) {
            Ok((dark, light)) => {
                return format!(
                    "<div class=\"diagram\"><div class=\"diagram-img\"><img class=\"only-dark\" alt=\"Mermaid diagram\" src=\"{}\"><img class=\"only-light\" alt=\"Mermaid diagram\" src=\"{}\"></div><details class=\"diagram-src\"><summary>Mermaid source</summary><div class=\"codeblock\"><div class=\"codehead\"><span class=\"lang\">mermaid</span><button type=\"button\" class=\"copy-code\">Copy</button></div><pre class=\"hl-code\"><code>{}</code></pre></div></details></div>",
                    svg_data_url(&dark),
                    svg_data_url(&light),
                    escape(code)
                );
            }
            Err(error) => {
                note = format!(
                    "<div class=\"diagram-error\">Diagram not drawn: {}</div>",
                    escape(&error)
                );
            }
        }
    }
    let body = if open && code.len() > 4_000 {
        // Still streaming: colors come once the block is complete.
        escape(code)
    } else {
        highlight(language, code)
    };
    format!(
        "<div class=\"codeblock\"><div class=\"codehead\"><span class=\"lang\">{}</span><button type=\"button\" class=\"copy-code\">Copy</button></div><pre class=\"hl-code\"><code>{body}</code></pre></div>{note}",
        escape(label)
    )
}

/// A reply's Markdown as HTML. `base` is the chat's folder, for relative
/// paths; `streaming` leaves an unfinished last code block undrawn.
#[must_use]
pub fn markdown(text: &str, base: &Path, streaming: bool) -> String {
    let options = Options::ENABLE_TABLES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_FOOTNOTES;
    let mut events: Vec<Event<'_>> = Vec::new();
    let mut code: Option<(String, String)> = None;
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => {
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split(|c: char| c.is_whitespace() || c == ',' || c == '{')
                        .next()
                        .unwrap_or_default()
                        .to_string(),
                    CodeBlockKind::Indented => String::new(),
                };
                code = Some((language, String::new()));
            }
            Event::Text(body) if code.is_some() => {
                if let Some((_, code)) = code.as_mut() {
                    code.push_str(&body);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                let (language, body) = code.take().unwrap_or_default();
                let source = text[range.clone()].trim_end();
                let open = streaming
                    && range.end >= text.trim_end().len()
                    && !(source.ends_with("```") || source.ends_with("~~~"))
                    || streaming && source.lines().count() < 2;
                events.push(Event::Html(CowStr::from(code_block_html(
                    &language, &body, open,
                ))));
            }
            // The model's own HTML is shown, not run.
            Event::Html(raw) | Event::InlineHtml(raw) => events.push(Event::Text(raw)),
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                title,
                id,
            }) => events.push(Event::Start(Tag::Link {
                link_type,
                dest_url: CowStr::from(link_target(&dest_url, base)),
                title,
                id,
            })),
            Event::Start(Tag::Image {
                link_type,
                dest_url,
                title,
                id,
            }) => events.push(Event::Start(Tag::Image {
                link_type,
                dest_url: CowStr::from(image_source(&dest_url, base)),
                title,
                id,
            })),
            other => events.push(other),
        }
    }
    let mut out = String::with_capacity(text.len() * 2);
    html::push_html(&mut out, events.into_iter());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(text: &str) -> String {
        markdown(text, Path::new("/work"), false)
    }

    #[test]
    fn raw_html_is_shown_as_text() {
        let html = render("hi <script>alert(1)</script>\n\n<img src=x onerror=alert(1)>");
        assert!(!html.contains("<script>"), "{html}");
        assert!(!html.contains("<img src=x"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
    }

    #[test]
    fn dangerous_links_are_neutralised() {
        let html =
            render("[a](javascript:alert(1)) [b](https://example.com) [c](data:text/html,x)");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("data:text"), "{html}");
        assert!(html.contains("href=\"https://example.com\""), "{html}");
    }

    #[test]
    fn local_images_and_links_go_through_the_file_route() {
        let html = render("![x](shot.png) [log](./out/log.txt)");
        assert!(
            html.contains("src=\"/api/file?path=/work/shot.png\""),
            "{html}"
        );
        assert!(
            html.contains("href=\"/api/file?path=/work/./out/log.txt\""),
            "{html}"
        );
    }

    #[test]
    fn code_blocks_are_highlighted_with_classes() {
        let html = render("```rust\nfn main() {}\n```");
        assert!(html.contains("class=\"codeblock\""), "{html}");
        assert!(html.contains("<span class=\"lang\">rust</span>"), "{html}");
        assert!(html.contains("hl-"), "{html}");
    }

    #[test]
    fn code_is_escaped() {
        let html = render("```\n<b>x</b>\n```");
        assert!(html.contains("&lt;b&gt;"), "{html}");
    }

    #[test]
    fn mermaid_blocks_become_images_once_complete() {
        let text = "```mermaid\nflowchart TD; A-->B\n```";
        let done = markdown(text, Path::new("/"), false);
        assert!(done.contains("data:image/svg+xml;base64,"), "{done}");
        let streaming = markdown("```mermaid\nflowchart TD; A-->", Path::new("/"), true);
        assert!(!streaming.contains("data:image/svg+xml"), "{streaming}");
    }

    #[test]
    fn tables_render() {
        let html = render("| a | b |\n|---|---|\n| 1 | 2 |");
        assert!(html.contains("<table>"), "{html}");
    }

    #[test]
    fn css_is_scoped_by_theme() {
        let css = highlight_css();
        assert!(css.contains("body.dark .hl-"), "{css}");
        assert!(css.contains("body.light .hl-"), "{css}");
    }
}
