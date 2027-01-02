//! `RenameSymbol`: a rename by the language server, in two steps. The first
//! call shows every edit and gives an id for exactly these edits to exactly
//! these files; the second, with that id, writes them. Nothing is written
//! when a file changed in between, lies outside of the project or may not
//! be edited, or when one write fails.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use runtime::{permission_enforcer::PermissionEnforcer, PermissionMode};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    code_search, from_value, lsp_tool, maybe_enforce_permission_check_with_mode, to_pretty_json,
    ToolSpec,
};

/// Edits and leftovers shown; the counts are always whole.
const MAX_SHOWN: usize = 100;

pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "RenameSymbol",
        description: "Rename a function, type, variable or other symbol everywhere with the language server (by meaning, so another symbol of the same name stays). First call: names the symbol by filePath and symbol (or line and character) and newName, writes nothing, and returns every edit, the places where the old name stays, and a preview id. Second call: the same with apply set to that id writes the edits; it is refused when a file changed since.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "filePath": { "type": "string", "description": "A file the symbol is in." },
                "symbol": { "type": "string", "description": "Its name; its definition in filePath is used, else its first mention." },
                "line": { "type": "integer", "minimum": 1 },
                "character": { "type": "integer", "minimum": 1 },
                "newName": { "type": "string" },
                "apply": { "type": "string", "description": "The preview id of the first call." }
            },
            "required": ["filePath", "newName"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::WorkspaceWrite,
    }]
}

pub(crate) fn execute(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Option<Result<String, String>> {
    (name == "RenameSymbol").then(|| {
        from_value::<RenameInput>(input)
            .and_then(|input| run(enforcer, &input))
            .and_then(to_pretty_json)
    })
}

#[derive(Debug, Deserialize)]
struct RenameInput {
    #[serde(rename = "filePath", alias = "path", alias = "file_path")]
    file_path: String,
    symbol: Option<String>,
    line: Option<u32>,
    character: Option<u32>,
    #[serde(rename = "newName", alias = "new_name")]
    new_name: String,
    apply: Option<String>,
}

/// A file with what it holds and what it will.
struct Changed {
    path: PathBuf,
    old: String,
    new: String,
    edits: usize,
}

fn run(enforcer: Option<&PermissionEnforcer>, input: &RenameInput) -> Result<Value, String> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let new_name = input.new_name.trim();
    if new_name.is_empty() || !new_name.trim_start_matches("r#").chars().all(is_word) {
        return Err(format!("`{new_name}` is not a name"));
    }
    let answer = lsp_tool::rename(
        &input.file_path,
        input.symbol.as_deref(),
        input.line,
        input.character,
        new_name,
    )?;
    let changed = changes(&answer.edit)?;
    if changed.is_empty() {
        return Err("the language server found nothing to rename there".to_string());
    }
    let cwd = std::env::current_dir()
        .and_then(|dir| dir.canonicalize())
        .map_err(|error| error.to_string())?;
    for file in &changed {
        check_scope(enforcer, &file.path, &answer.root)?;
    }
    let id = preview_id(&changed);
    let shown = |path: &Path| {
        path.strip_prefix(&cwd)
            .unwrap_or(path)
            .display()
            .to_string()
    };
    let files = changed
        .iter()
        .map(|file| json!({ "file": shown(&file.path), "edits": file.edits }))
        .collect::<Vec<_>>();
    if let Some(apply) = &input.apply {
        if *apply != id {
            return Err(format!(
                "not applied: the edits are not those of preview {apply} any more (a file changed since, or the input is different). Call again without apply to see the new edits"
            ));
        }
        write_all(&changed)?;
        return Ok(json!({ "renamed": true, "files": files }));
    }
    let mut edits = Vec::new();
    for file in &changed {
        for (number, (old, new)) in file.old.lines().zip(file.new.lines()).enumerate() {
            if old != new {
                edits.push(format!(
                    "{}:{}  {}  →  {}",
                    shown(&file.path),
                    number + 1,
                    old.trim(),
                    new.trim()
                ));
            }
        }
    }
    let stays = mentions_left(&answer.root, &answer.old_name, &changed);
    let more = |all: usize| all.saturating_sub(MAX_SHOWN);
    Ok(json!({
        "renamed": false,
        "preview": id,
        "files": files,
        "edits": edits.iter().take(MAX_SHOWN).collect::<Vec<_>>(),
        "edits_not_shown": more(edits.len()),
        "old_name_stays_at": stays.iter().take(MAX_SHOWN).collect::<Vec<_>>(),
        "stays_not_shown": more(stays.len()),
        "next": "Check the edits, and the places where the old name stays (comments, strings, other symbols of that name, code the server does not build). Then call again with apply set to the preview id.",
    }))
}

/// Only files of the project, in the folder ene works in, that the file
/// tools may edit too.
fn check_scope(
    enforcer: Option<&PermissionEnforcer>,
    path: &Path,
    root: &Path,
) -> Result<(), String> {
    let real = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    let in_workspace =
        super::workspace::path_within_current_workspace(&real.display().to_string(), false);
    if !real.starts_with(root) || !in_workspace {
        return Err(format!(
            "not renamed: it would change {}, which is outside of this project",
            path.display()
        ));
    }
    maybe_enforce_permission_check_with_mode(
        enforcer,
        "edit_file",
        &json!({ "path": path.display().to_string() }),
        PermissionMode::WorkspaceWrite,
    )
    .map_err(|reason| {
        format!(
            "not renamed: {} may not be edited: {reason}",
            path.display()
        )
    })
}

/// The files an LSP `WorkspaceEdit` changes.
fn changes(edit: &Value) -> Result<Vec<Changed>, String> {
    let mut by_file: BTreeMap<PathBuf, Vec<Value>> = BTreeMap::new();
    let mut add = |uri: &str, edits: &Value| {
        by_file
            .entry(PathBuf::from(lsp_tool::uri_path(uri)))
            .or_default()
            .extend(edits.as_array().into_iter().flatten().cloned());
    };
    if let Some(documents) = edit.get("documentChanges").and_then(Value::as_array) {
        for document in documents {
            let Some(uri) = document
                .pointer("/textDocument/uri")
                .and_then(Value::as_str)
            else {
                return Err(
                    "not renamed: this rename also moves a file; rename the file yourself and fix its uses"
                        .to_string(),
                );
            };
            add(uri, &document["edits"]);
        }
    } else if let Some(files) = edit.get("changes").and_then(Value::as_object) {
        for (uri, edits) in files {
            add(uri, edits);
        }
    }
    by_file
        .into_iter()
        .map(|(path, edits)| {
            let old = std::fs::read_to_string(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let new = with_edits(&old, &edits)
                .ok_or_else(|| format!("{}: the server's edits do not fit it", path.display()))?;
            Ok(Changed {
                path,
                old,
                new,
                edits: edits.len(),
            })
        })
        .collect()
}

/// `text` with LSP text edits applied; `None` when one is out of range or
/// two overlap.
fn with_edits(text: &str, edits: &[Value]) -> Option<String> {
    let mut ranges = edits
        .iter()
        .map(|edit| {
            let start = offset(text, edit.pointer("/range/start")?)?;
            let end = offset(text, edit.pointer("/range/end")?)?;
            (start <= end).then_some((start, end, edit.get("newText")?.as_str()?))
        })
        .collect::<Option<Vec<_>>>()?;
    ranges.sort_by_key(|(start, end, _)| (*start, *end));
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, new) in ranges {
        out.push_str(text.get(at..start)?);
        out.push_str(new);
        at = end;
    }
    out.push_str(text.get(at..)?);
    Some(out)
}

/// The byte an LSP position (line, UTF-16 units) is at.
fn offset(text: &str, position: &Value) -> Option<usize> {
    let line = usize::try_from(position.get("line")?.as_u64()?).ok()?;
    let units = usize::try_from(position.get("character")?.as_u64()?).ok()?;
    let start = if line == 0 {
        0
    } else {
        text.match_indices('\n').nth(line - 1)?.0 + 1
    };
    let mut passed = 0;
    for (at, c) in text[start..].char_indices() {
        if passed >= units {
            return Some(start + at);
        }
        if c == '\n' {
            return None;
        }
        passed += c.len_utf16();
    }
    (passed >= units).then_some(text.len())
}

fn preview_id(changed: &[Changed]) -> String {
    let mut all = String::new();
    for file in changed {
        all.push_str(&format!(
            "{}\0{}\0{}\0",
            file.path.display(),
            file.old,
            file.new
        ));
    }
    code_search::fingerprint(&all)
}

/// Writes every file, or none: each goes to a temporary file first, and a
/// failure puts back what was replaced.
fn write_all(changed: &[Changed]) -> Result<(), String> {
    let temporary = |path: &Path| path.with_extension(format!("ene-rename-{}", std::process::id()));
    let clean = || {
        for file in changed {
            let _ = std::fs::remove_file(temporary(&file.path));
        }
    };
    for file in changed {
        let written = std::fs::write(temporary(&file.path), &file.new).and_then(|()| {
            let permissions = std::fs::metadata(&file.path)?.permissions();
            std::fs::set_permissions(temporary(&file.path), permissions)
        });
        if let Err(error) = written {
            clean();
            return Err(format!("nothing renamed: {}: {error}", file.path.display()));
        }
    }
    for (done, file) in changed.iter().enumerate() {
        if let Err(error) = std::fs::rename(temporary(&file.path), &file.path) {
            for earlier in &changed[..done] {
                let _ = std::fs::write(&earlier.path, &earlier.old);
            }
            clean();
            return Err(format!("nothing renamed: {}: {error}", file.path.display()));
        }
    }
    Ok(())
}

/// Lines that still have the old name as a word once `changed` is written.
fn mentions_left(root: &Path, old_name: &str, changed: &[Changed]) -> Vec<String> {
    let mut left = Vec::new();
    for file in code_search::list_files(root) {
        if code_search::language(&file).is_none() {
            continue;
        }
        let path = root.join(&file);
        let text = match changed.iter().find(|changed| changed.path == path) {
            Some(changed) => changed.new.clone(),
            None => std::fs::read_to_string(&path).unwrap_or_default(),
        };
        for (number, line) in text.lines().enumerate() {
            if code_search::word_at(line, old_name).is_some() {
                let line = line.trim().chars().take(120).collect::<String>();
                left.push(format!("{file}:{}  {line}", number + 1));
            }
        }
    }
    left
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(line: u32, from: u32, to: u32, text: &str) -> Value {
        json!({"range": {"start": {"line": line, "character": from}, "end": {"line": line, "character": to}}, "newText": text})
    }

    #[test]
    fn edits_count_in_utf16_and_must_fit() {
        let text = "a = 1\n/*𝄞é*/ a + a";
        let edits = [
            edit(1, 12, 13, "bb"),
            edit(0, 0, 1, "bb"),
            edit(1, 8, 9, "bb"),
        ];
        assert_eq!(
            with_edits(text, &edits).as_deref(),
            Some("bb = 1\n/*𝄞é*/ bb + bb")
        );
        assert_eq!(with_edits(text, &[edit(9, 0, 1, "x")]), None);
        assert_eq!(
            with_edits(text, &[edit(0, 0, 3, "x"), edit(0, 1, 2, "y")]),
            None
        );
    }

    /// Runs only where clangd is installed.
    #[test]
    fn a_rename_is_previewed_then_written_unless_a_file_changed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("main.c");
        std::fs::write(
            &file,
            "int add(int a) { return a; }\n/* add */\nint main(void) { return add(1); }\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("compile_flags.txt"), "").unwrap();
        let input = |apply: Option<String>| RenameInput {
            file_path: file.display().to_string(),
            symbol: Some("add".into()),
            line: None,
            character: None,
            new_name: "plus".into(),
            apply,
        };
        let answer = match lsp_tool::rename(&input(None).file_path, Some("add"), None, None, "plus")
        {
            Ok(answer) => answer,
            Err(error) if error.contains("no cpp language server") => return,
            Err(error) => panic!("{error}"),
        };
        let changed = changes(&answer.edit).unwrap();
        assert_eq!((changed.len(), changed[0].edits), (1, 2));
        assert_eq!(
            mentions_left(&answer.root, "add", &changed),
            ["main.c:2  /* add */"]
        );
        // Outside of the folder ene works in.
        let refused = run(None, &input(None)).unwrap_err();
        assert!(refused.contains("outside of this project"), "{refused}");
        let id = preview_id(&changed);
        write_all(&changed).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            "int plus(int a) { return a; }\n/* add */\nint main(void) { return plus(1); }\n"
        );
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            2,
            "no temporary files"
        );
        std::fs::write(&file, "int add(int b) { return b; }\n").unwrap();
        let again =
            lsp_tool::rename(&input(None).file_path, Some("add"), None, None, "plus").unwrap();
        assert_ne!(preview_id(&changes(&again.edit).unwrap()), id);
    }

    /// Runs only where rust-analyzer is installed.
    #[test]
    fn rust_symbols_of_one_name_are_told_apart_across_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        for (file, text) in [
            (
                "Cargo.toml",
                "[package]\nname = \"x\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "src/lib.rs",
                "pub mod a;\npub mod b;\npub fn both() -> u8 {\n    a::go() + b::go()\n}\n",
            ),
            ("src/a.rs", "pub fn go() -> u8 {\n    1\n}\n"),
            ("src/b.rs", "pub fn go() -> u8 {\n    2\n}\n"),
        ] {
            std::fs::write(root.join(file), text).unwrap();
        }
        let a = root.join("src/a.rs").display().to_string();
        let answer = match lsp_tool::rename(&a, Some("go"), None, None, "first") {
            Ok(answer) => answer,
            Err(error) if error.contains("no rust language server") => return,
            Err(error) => panic!("{error}"),
        };
        write_all(&changes(&answer.edit).unwrap()).unwrap();
        let read = |file: &str| std::fs::read_to_string(root.join(file)).unwrap();
        assert!(read("src/lib.rs").contains("a::first() + b::go()"));
        assert!(read("src/a.rs").contains("fn first") && read("src/b.rs").contains("fn go"));
        let ask = |file: &str, symbol: &str| {
            lsp_tool::execute(
                "LSP",
                &json!({"operation": "incomingCalls", "filePath": root.join(file), "symbol": symbol}),
            )
            .unwrap()
            .unwrap()
        };
        // The server knows the new text, in both files.
        for (file, symbol) in [("src/a.rs", "first"), ("src/b.rs", "go")] {
            let found = ask(file, symbol);
            assert!(
                found.contains("function both") && found.contains("\"language server\""),
                "{found}"
            );
        }
    }
}
