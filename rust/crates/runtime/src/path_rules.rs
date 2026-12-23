//! Rule files for certain files only: `paths:` in the frontmatter of a file
//! in `.ene/rules/`, `.claude/rules/`, … (Cursor's `globs:` too, unless
//! `alwaysApply: true`). They are left out of the system prompt and come
//! with the first tool call that touches a matching file (see
//! [`crate::context_hints`]).
//!
//! ```text
//! ---
//! paths: src/api/**/*.ts, **/*.{sql,prisma}
//! ---
//! ```

use std::path::{Path, PathBuf};

use crate::memory::frontmatter_field;

/// A rule file that applies to files matching `patterns`.
#[derive(Debug, Clone)]
pub struct PathRule {
    pub path: PathBuf,
    /// The rule without its frontmatter.
    pub text: String,
    patterns: Vec<glob::Pattern>,
}

impl PathRule {
    /// Whether the rule applies to `relative` (to the project's root).
    #[must_use]
    pub fn matches(&self, relative: &Path) -> bool {
        let options = glob::MatchOptions {
            require_literal_separator: true,
            ..glob::MatchOptions::default()
        };
        self.patterns
            .iter()
            .any(|pattern| pattern.matches_path_with(relative, options))
    }
}

/// The rule in the file at `path` when it is for certain files only.
#[must_use]
pub fn parse(path: &Path, content: &str) -> Option<PathRule> {
    let always = frontmatter_field(content, "alwaysApply").as_deref() == Some("true");
    let globs = list(content, "paths")
        .or_else(|| list(content, "globs").filter(|_| !always))
        .filter(|globs| !globs.is_empty())?;
    let patterns = globs
        .iter()
        .flat_map(|glob| expand_braces(glob))
        .filter_map(|glob| glob::Pattern::new(&anywhere(&glob)).ok())
        .collect();
    Some(PathRule {
        path: path.to_path_buf(),
        text: body(content).trim().to_string(),
        patterns,
    })
}

/// A pattern without a folder matches in every folder, as in `.gitignore`.
fn anywhere(glob: &str) -> String {
    let glob = glob.trim_start_matches("./").trim_start_matches('/');
    if glob.contains('/') {
        glob.to_string()
    } else {
        format!("**/{glob}")
    }
}

/// A frontmatter list: `key: a, b`, `key: [a, b]`, or `- a` lines.
fn list(content: &str, key: &str) -> Option<Vec<String>> {
    let mut lines = content.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    let mut lines = lines.take_while(|line| line.trim() != "---");
    let value = lines.find_map(|line| line.strip_prefix(key)?.trim_start().strip_prefix(':'))?;
    let value = value.trim();
    let clean = |item: &str| item.trim().trim_matches(['"', '\'']).to_string();
    let items: Vec<String> = if value.is_empty() {
        lines
            .map_while(|line| line.trim().strip_prefix("- "))
            .map(clean)
            .collect()
    } else {
        split_outside_braces(value.trim_start_matches('[').trim_end_matches(']'))
            .iter()
            .map(|item| clean(item))
            .collect()
    };
    Some(items.into_iter().filter(|item| !item.is_empty()).collect())
}

/// `a, b.{c,d}` at its commas, but not those in braces.
fn split_outside_braces(text: &str) -> Vec<String> {
    let mut items = vec![String::new()];
    let mut depth = 0_usize;
    for ch in text.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                items.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(item) = items.last_mut() {
            item.push(ch);
        }
    }
    items
}

/// `*.{ts,tsx}` as `*.ts` and `*.tsx` (at most 64; nested ones too).
fn expand_braces(glob: &str) -> Vec<String> {
    let mut done = Vec::new();
    let mut open = vec![glob.to_string()];
    while let Some(glob) = open.pop() {
        let end = glob.find('}');
        let start = end.and_then(|end| glob[..end].rfind('{'));
        match (start, end) {
            (Some(start), Some(end)) if open.len() + done.len() < 64 => {
                for choice in glob[start + 1..end].split(',') {
                    open.push(format!("{}{choice}{}", &glob[..start], &glob[end + 1..]));
                }
            }
            _ => done.push(glob),
        }
    }
    done
}

fn body(content: &str) -> &str {
    content
        .strip_prefix("---")
        .and_then(|rest| rest.find("\n---").map(|end| &rest[end + 4..]))
        .unwrap_or(content)
}

#[cfg(test)]
mod tests {
    use super::parse;
    use std::path::Path;

    #[test]
    fn a_rule_applies_to_the_files_its_paths_name() {
        let rule = |head: &str| parse(Path::new("r.md"), &format!("---\n{head}\n---\nBe kind.\n"));
        let api = rule("paths: src/api/**/*.{ts,tsx}, \"*.sql\"").expect("rule");
        assert_eq!(api.text, "Be kind.");
        for yes in ["src/api/a.ts", "src/api/x/y/b.tsx", "q.sql", "db/q.sql"] {
            assert!(api.matches(Path::new(yes)), "{yes}");
        }
        for no in ["src/a.ts", "src/api/a.js", "x/src/api/a.ts"] {
            assert!(!api.matches(Path::new(no)), "{no}");
        }
        let listed =
            rule("name: x\npaths:\n  - docs/*.md\n  - '**/*.rst'\nother: y").expect("rule");
        assert!(listed.matches(Path::new("docs/a.md")));
        assert!(!listed.matches(Path::new("docs/x/a.md")));
        assert!(listed.matches(Path::new("a.rst")));
        assert!(rule("globs: *.py").is_some());
        assert!(rule("globs: *.py\nalwaysApply: true").is_none());
        assert!(rule("description: all files").is_none());
        assert!(rule("paths:").is_none());
        assert!(
            parse(Path::new("r.md"), "paths: *.py").is_none(),
            "no frontmatter"
        );
    }
}
