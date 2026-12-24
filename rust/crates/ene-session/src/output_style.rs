//! Output styles and the advisor: sections of the system prompt.

#[allow(clippy::wildcard_imports)]
use crate::*;

/// An output style: extra instructions for how replies are written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputStyle {
    pub name: String,
    pub description: String,
    pub prompt: String,
}

fn builtin_styles() -> Vec<OutputStyle> {
    let style = |name: &str, description: &str, prompt: &str| OutputStyle {
        name: name.to_string(),
        description: description.to_string(),
        prompt: prompt.to_string(),
    };
    vec![
        style("default", "ene's normal replies", ""),
        style(
            "explanatory",
            "Explains implementation choices and codebase patterns as it works",
            "While you work, add short \"Insight\" notes (2-3 bullets) that explain why you chose an approach and what patterns in this codebase it follows. Keep the notes specific to the code at hand, not general programming advice.",
        ),
        style(
            "learning",
            "Pauses to let you write small pieces yourself, to learn by doing",
            "Teach while you work. For a meaningful but small piece of the change (a function body, a condition, a test case), leave a `TODO(human)` marker and ask the user to write it, explaining what it needs to do and why. Do everything else yourself, and add short insight notes about the decisions involved.",
        ),
        style(
            "concise",
            "Short, direct replies",
            "Be brief. Answer in as few sentences as the content allows, skip preambles and summaries, and show only the code that changed.",
        ),
    ]
}

/// Custom styles: markdown files with `name`/`description` frontmatter in
/// `.ene/output-styles/` or `.claude/output-styles/`, in the project or the
/// user folder (Claude Code's format).
fn custom_styles(cwd: &Path) -> Vec<OutputStyle> {
    let mut dirs = vec![
        cwd.join(".ene").join("output-styles"),
        cwd.join(".claude").join("output-styles"),
        runtime::default_config_home().join("output-styles"),
    ];
    if let Some(claude) = runtime::claude_config_home() {
        dirs.push(claude.join("output-styles"));
    }
    let mut styles = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
            .collect();
        paths.sort();
        for path in paths {
            if let Some(style) = parse_style_file(&path) {
                if !styles
                    .iter()
                    .any(|known: &OutputStyle| known.name == style.name)
                {
                    styles.push(style);
                }
            }
        }
    }
    styles
}

/// The names `/output-style` takes in `cwd`.
pub fn output_style_names(cwd: &Path) -> Vec<String> {
    builtin_styles()
        .into_iter()
        .chain(custom_styles(cwd))
        .map(|style| style.name)
        .collect()
}

fn parse_style_file(path: &Path) -> Option<OutputStyle> {
    let text = fs::read_to_string(path).ok()?;
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let (mut name, mut description, mut body) = (stem, String::new(), text.as_str());
    if let Some(rest) = text.strip_prefix("---") {
        if let Some((front, after)) = rest.split_once("\n---") {
            for line in front.lines() {
                if let Some((key, value)) = line.split_once(':') {
                    let value = value.trim().trim_matches('"').to_string();
                    match key.trim() {
                        "name" if !value.is_empty() => name = value,
                        "description" => description = value,
                        _ => {}
                    }
                }
            }
            body = after;
        }
    }
    Some(OutputStyle {
        name,
        description,
        prompt: body.trim().to_string(),
    })
}

/// Every style that can be chosen, built-in first.
pub fn all_styles() -> Vec<OutputStyle> {
    let cwd = env::current_dir().unwrap_or_default();
    let mut styles = builtin_styles();
    for style in custom_styles(&cwd) {
        if let Some(existing) = styles.iter_mut().find(|known| known.name == style.name) {
            *existing = style;
        } else {
            styles.push(style);
        }
    }
    styles
}

/// The style saved with `/output-style`, if it is not the default.
pub fn saved_output_style() -> Option<OutputStyle> {
    let name = runtime::read_user_setting("outputStyle")?;
    all_styles()
        .into_iter()
        .find(|style| style.name.eq_ignore_ascii_case(&name))
        .filter(|style| !style.prompt.is_empty())
}

/// The system prompt section for a style.
pub fn output_style_section(style: &OutputStyle) -> String {
    format!("# Output Style: {}\n{}", style.name, style.prompt)
}

/// The section `/advisor` adds to the system prompt.
pub fn advisor_section(model: &str) -> String {
    format!(
        "# Advisor\nThe user set `{model}` as your advisor. At key moments (before committing to an \
         approach on a non-trivial task, when stuck after a couple of failed attempts, and before \
         declaring a multi-step task done) consult it with the Agent tool, `model: \"{model}\"`, \
         giving it the goal, what you know and the decision you face, and asking for a short \
         recommendation without editing anything. Weigh its advice; you make the call. Do not \
         consult it for routine steps."
    )
}

#[cfg(test)]
mod tests {
    use super::parse_style_file;

    #[test]
    fn style_files_use_claude_code_frontmatter() {
        let dir = std::env::temp_dir().join(format!("ene-style-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("pirate.md");
        std::fs::write(
            &path,
            "---\nname: Pirate\ndescription: Talks like a pirate\n---\n\nAnswer like a pirate.\n",
        )
        .expect("write");
        let style = parse_style_file(&path).expect("style");
        std::fs::remove_dir_all(dir).ok();
        assert_eq!(style.name, "Pirate");
        assert_eq!(style.description, "Talks like a pirate");
        assert_eq!(style.prompt, "Answer like a pirate.");
    }
}
