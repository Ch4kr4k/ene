//! Reading, writing, editing and finding files, documents included.

#[allow(clippy::wildcard_imports)]
use super::*;

#[allow(clippy::too_many_lines)]
pub(crate) fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file",
            description: "Read a file from the workspace. Text files are returned as-is (use offset/limit for long files). Also reads documents as text: Excel and other spreadsheets (.xlsx/.xlsm/.xls/.xlsb/.ods) as tables with cell addresses (sheet, range like \"A1:D50\", formulas=true to show formulas), Word (.docx) and PowerPoint (.pptx) as markdown-style text, PDF by page (pages like \"1-10\"), and Jupyter notebooks (.ipynb) as cells with outputs.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 0, "description": "Line to start after (0 = from the top); a line number, not a character position" },
                    "limit": { "type": "integer", "minimum": 1, "description": "Number of lines to read" },
                    "sheet": { "type": "string", "description": "Spreadsheets: only this sheet" },
                    "range": { "type": "string", "description": "Spreadsheets: A1 range, e.g. A1:D50" },
                    "formulas": { "type": "boolean", "description": "Spreadsheets: append [=FORMULA] to formula cells" },
                    "pages": { "type": "string", "description": "PDF: page or range, e.g. 3 or 1-10 (default first 50)" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "write_file",
            description: "Create a text file in the workspace, or replace one completely. To change part of an existing file use edit_file: it sends only the change, while rewriting resends the whole file and can drop code that was there. An existing file must be read with read_file first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_docx",
            description: "Create a Word document (.docx) from markdown: # headings, paragraphs, - bullets and 1. numbered lists (indent 2 spaces per level), **bold**, *italic*, `code`, [links](url), | tables |, ``` code blocks ```, > quotes and --- rules. Produces real Word styles (Title, Heading 1-6, List Paragraph). Overwrites the file if it exists (read it first).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "markdown": { "type": "string", "description": "Document content in markdown" },
                    "title": { "type": "string", "description": "Optional document title (Title style, before the content)" },
                    "page_size": { "type": "string", "enum": ["A4", "Letter"], "description": "Default A4" }
                },
                "required": ["path", "markdown"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_pptx",
            description: "Create a PowerPoint deck (.pptx, 16:9). Optional title slide (title/subtitle), then content slides with a title and any of: bullets (prefix with 2 spaces per sub-level; **bold** spans allowed), a table (table_headers + table_rows), and an image (path to png/jpg/gif). Keep bullets short (max ~6 per slide). Overwrites the file if it exists (read it first).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "title": { "type": "string", "description": "Title slide heading (omit for no title slide)" },
                    "subtitle": { "type": "string" },
                    "slides": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "title": { "type": "string" },
                                "bullets": { "type": "array", "items": { "type": "string" } },
                                "table_headers": { "type": "array", "items": { "type": "string" } },
                                "table_rows": { "type": "array", "items": { "type": "array", "items": { "type": "string" } } },
                                "image": { "type": "string", "description": "Image file path" }
                            },
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["path", "slides"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "write_xlsx",
            description: "Create or update an Excel workbook (.xlsx). Opens the file if it exists (otherwise creates it), writes values to one sheet (created if missing), and saves, keeping existing formatting. Use 'cells' for individual cells ({\"A1\": \"Name\", \"B2\": 42, \"C2\": \"=SUM(B2:B10)\"}) and/or 'rows' for a block of rows starting at start_cell. Strings starting with '=' are formulas. null clears a cell. Read the workbook first if it exists.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "sheet": { "type": "string", "description": "Sheet name (default: first sheet, or Sheet1 for new files)" },
                    "cells": { "type": "object", "description": "Map of cell address to value", "additionalProperties": {} },
                    "rows": { "type": "array", "items": { "type": "array", "items": {} }, "description": "2D array of values" },
                    "start_cell": { "type": "string", "description": "Top-left cell for rows (default A1)" },
                    "bold_first_row": { "type": "boolean", "description": "Bold the first written row (header)" },
                    "delete_sheet": { "type": "string", "description": "Name of a sheet to delete" }
                },
                "required": ["path"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "edit_file",
            description: "Replace old_string with new_string in a workspace file: the way to change an existing file, including fixing compiler errors one at a time. new_string replaces only the matched text, not the whole file. Use write_file only for new files or when nearly every line changes. Read the file with read_file first.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "old_string": { "type": "string" },
                    "new_string": { "type": "string" },
                    "replace_all": { "type": "boolean" }
                },
                "required": ["path", "old_string", "new_string"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::WorkspaceWrite,
        },
        ToolSpec {
            name: "glob_search",
            description: "Find files by glob pattern.",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
        ToolSpec {
            name: "grep_search",
            description: "Search file contents with a regex pattern. Skips .git, .ene, node_modules, target, dist, .build and coverage below the searched path (search inside one by naming it as the path).",
            input_schema: json!({
                "type": "object",
                "properties": {
                    "pattern": { "type": "string" },
                    "path": { "type": "string" },
                    "glob": { "type": "string" },
                    "output_mode": { "type": "string", "enum": ["content", "files_with_matches", "count"], "description": "content: matching lines; files_with_matches (default): file names only; count: matches per file" },
                    "-B": { "type": "integer", "minimum": 0 },
                    "-A": { "type": "integer", "minimum": 0 },
                    "-C": { "type": "integer", "minimum": 0 },
                    "context": { "type": "integer", "minimum": 0 },
                    "-n": { "type": "boolean" },
                    "-i": { "type": "boolean" },
                    "type": { "type": "string" },
                    "head_limit": { "type": "integer", "minimum": 1 },
                    "offset": { "type": "integer", "minimum": 0 },
                    "multiline": { "type": "boolean" }
                },
                "required": ["pattern"],
                "additionalProperties": false
            }),
            required_permission: PermissionMode::ReadOnly,
        },
    ]
}

pub(crate) fn execute(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Option<Result<String, String>> {
    Some(match name {
        "read_file" => call_read_file(enforcer, name, input),
        "write_file" => call_write_file(enforcer, name, input),
        "write_docx" => call_write_docx(enforcer, name, input),
        "write_pptx" => call_write_pptx(enforcer, name, input),
        "write_xlsx" => call_write_xlsx(enforcer, name, input),
        "edit_file" => call_edit_file(enforcer, name, input),
        "glob_search" => call_glob_search(enforcer, name, input),
        "grep_search" => call_grep_search(enforcer, name, input),
        _ => return None,
    })
}

fn call_read_file(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let file_input: ReadFileInput = from_value(input)?;
    let required_mode = classify_read_path_permission(&file_input.path, false);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    // Images are shown to the model instead of refused as binary.
    let path = Path::new(&file_input.path);
    if is_image_path(path) && path.extension().is_some_and(|ext| ext != "svg") && path.is_file() {
        return media::image_result(path, None);
    }
    // Memories in use stay ranked as active.
    runtime::touch_memory(&file_input.path);
    run_read_file(file_input)
}

fn call_write_file(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let file_input: WriteFileInput = from_value(input)?;
    let required_mode = classify_file_path_permission(&file_input.path, true);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    let old = std::fs::read_to_string(&file_input.path).unwrap_or_default();
    let note = leangate::before_write(name, &file_input.path, &old, &file_input.content)?;
    let path = file_input.path.clone();
    let output = run_write_file(file_input)?;
    leangate::record_edit(&path);
    runtime::touch_memory(&path);
    Ok(leangate::annotate(output, note))
}

fn call_write_docx(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let docx_input: WriteDocxInput = from_value(input)?;
    let required_mode = classify_file_path_permission(&docx_input.path, true);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    run_write_docx(&docx_input)
}

fn call_write_pptx(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let pptx_input: WritePptxInput = from_value(input)?;
    let required_mode = std::iter::once(classify_file_path_permission(&pptx_input.path, true))
        .chain(
            pptx_input
                .slides
                .iter()
                .filter_map(|slide| slide.image.as_deref())
                .map(|image| classify_read_path_permission(image, false)),
        )
        .max()
        .unwrap_or(PermissionMode::WorkspaceWrite);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    run_write_pptx(&pptx_input)
}

fn call_write_xlsx(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let xlsx_input: WriteXlsxInput = from_value(input)?;
    let required_mode = classify_file_path_permission(&xlsx_input.path, true);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    run_write_xlsx(&xlsx_input)
}

fn call_edit_file(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let file_input: EditFileInput = from_value(input)?;
    let required_mode = classify_file_path_permission(&file_input.path, false);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    let note = leangate::before_write(
        name,
        &file_input.path,
        &file_input.old_string,
        &file_input.new_string,
    )?;
    let path = file_input.path.clone();
    let output = run_edit_file(file_input)?;
    leangate::record_edit(&path);
    runtime::touch_memory(&path);
    Ok(leangate::annotate(output, note))
}

fn call_glob_search(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let glob_input: GlobSearchInputValue = from_value(input)?;
    let required_mode = classify_glob_permission(&glob_input);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    run_glob_search(glob_input)
}

fn call_grep_search(
    enforcer: Option<&PermissionEnforcer>,
    name: &str,
    input: &Value,
) -> Result<String, String> {
    let grep_input: GrepSearchInput = from_value(input)?;
    let required_mode = classify_grep_permission(&grep_input);
    maybe_enforce_permission_check_with_mode(enforcer, name, input, required_mode)?;
    run_grep_search(grep_input)
}

// Models trained on other agents (Claude Code, opencode) send their
// argument names (`file_path`, `filePath`, `oldString`, …); accept those too
// instead of failing the call with "missing field".
#[derive(Debug, Deserialize)]
pub(crate) struct ReadFileInput {
    #[serde(alias = "file_path", alias = "filePath", alias = "filename")]
    pub(crate) path: String,
    pub(crate) offset: Option<usize>,
    pub(crate) limit: Option<usize>,
    pub(crate) sheet: Option<String>,
    pub(crate) range: Option<String>,
    pub(crate) formulas: Option<bool>,
    pub(crate) pages: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WriteDocxInput {
    pub(crate) path: String,
    pub(crate) markdown: String,
    pub(crate) title: Option<String>,
    pub(crate) page_size: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WritePptxInput {
    pub(crate) path: String,
    pub(crate) title: Option<String>,
    pub(crate) subtitle: Option<String>,
    pub(crate) slides: Vec<WritePptxSlide>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WritePptxSlide {
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) bullets: Vec<String>,
    #[serde(default)]
    pub(crate) table_headers: Vec<String>,
    #[serde(default)]
    pub(crate) table_rows: Vec<Vec<String>>,
    pub(crate) image: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WriteXlsxInput {
    pub(crate) path: String,
    pub(crate) sheet: Option<String>,
    #[serde(default)]
    pub(crate) cells: serde_json::Map<String, Value>,
    #[serde(default)]
    pub(crate) rows: Vec<Vec<Value>>,
    pub(crate) start_cell: Option<String>,
    pub(crate) bold_first_row: Option<bool>,
    pub(crate) delete_sheet: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WriteFileInput {
    #[serde(alias = "file_path", alias = "filePath", alias = "filename")]
    pub(crate) path: String,
    #[serde(alias = "contents", alias = "text")]
    pub(crate) content: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct EditFileInput {
    #[serde(alias = "file_path", alias = "filePath", alias = "filename")]
    pub(crate) path: String,
    #[serde(alias = "oldString", alias = "old_str", alias = "old")]
    pub(crate) old_string: String,
    #[serde(alias = "newString", alias = "new_str", alias = "new")]
    pub(crate) new_string: String,
    #[serde(alias = "replaceAll")]
    pub(crate) replace_all: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GlobSearchInputValue {
    pub(crate) pattern: String,
    pub(crate) path: Option<String>,
}

/// Largest document `read_file` will open.
pub(crate) const MAX_DOCUMENT_BYTES: u64 = 64 * 1024 * 1024;

/// A file's size and modification time when the model last saw it.
pub(crate) type FileStamp = (u64, Option<std::time::SystemTime>);

pub(crate) enum SeenState {
    /// Read (or written) and unchanged since, or not an existing file.
    Seen,
    Changed(PathBuf),
    Unread(PathBuf),
}

/// The most of a refused file's text shown in the refusal.
pub(crate) const REFUSAL_CONTENT_LINES: usize = 400;

pub(crate) const REFUSAL_CONTENT_CHARS: usize = 24_000;

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_read_file(input: ReadFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, false)?;
    if let Some(output) = read_document_file(&input, &workspace)? {
        note_file_seen(&input.path);
        return to_pretty_json(output);
    }
    let output = read_file_in_workspace(&input.path, input.offset, input.limit, &workspace)
        .map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

/// Canonical form of a document path, rejecting paths outside `workspace`.
pub(crate) fn document_path_in_workspace(
    path: &str,
    workspace: &Path,
    allow_missing: bool,
) -> Result<PathBuf, String> {
    let absolute = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        std::env::current_dir()
            .map_err(|error| error.to_string())?
            .join(path)
    };
    let resolved = match absolute.canonicalize() {
        Ok(canonical) => canonical,
        Err(error) if !allow_missing => return Err(format!("{}: {error}", absolute.display())),
        Err(_) => {
            let name = absolute
                .file_name()
                .ok_or_else(|| format!("invalid path: {path}"))?;
            absolute
                .parent()
                .and_then(|parent| parent.canonicalize().ok())
                .map_or_else(|| absolute.clone(), |parent| parent.join(name))
        }
    };
    let root = workspace
        .canonicalize()
        .unwrap_or_else(|_| workspace.to_path_buf());
    if !resolved.starts_with(&root) {
        return Err(format!(
            "path {} escapes workspace boundary {}",
            resolved.display(),
            root.display()
        ));
    }
    Ok(resolved)
}

/// Renders Office documents, PDFs and notebooks for `read_file`; `None` for
/// plain files (and notebooks that are not nbformat 4).
pub(crate) fn read_document_file(
    input: &ReadFileInput,
    workspace: &Path,
) -> Result<Option<runtime::ReadFileOutput>, String> {
    if documents::DocumentKind::from_path(Path::new(&input.path)).is_none() {
        return Ok(None);
    }
    let path = document_path_in_workspace(&input.path, workspace, false)?;
    let size = std::fs::metadata(&path)
        .map_err(|error| error.to_string())?
        .len();
    if size > MAX_DOCUMENT_BYTES {
        return Err(format!(
            "document is too large ({size} bytes, max {MAX_DOCUMENT_BYTES} bytes)"
        ));
    }
    let options = documents::ReadOptions {
        sheet: input.sheet.clone(),
        range: input.range.clone(),
        max_rows: None,
        formulas: input.formulas.unwrap_or(false),
        pages: input.pages.clone(),
    };
    let Some(text) = documents::read_document(&path, &options)? else {
        return Ok(None);
    };
    let lines: Vec<&str> = text.lines().collect();
    let start = input.offset.unwrap_or(0).min(lines.len());
    let end = input.limit.map_or(lines.len(), |limit| {
        start.saturating_add(limit).min(lines.len())
    });
    Ok(Some(runtime::ReadFileOutput {
        kind: "document".to_string(),
        file: runtime::TextFilePayload {
            file_path: path.to_string_lossy().into_owned(),
            content: lines[start..end].join("\n"),
            num_lines: end - start,
            start_line: start + 1,
            total_lines: lines.len(),
        },
    }))
}

pub(crate) fn document_write_result(
    path: &Path,
    existed: bool,
    summary: &str,
) -> Result<String, String> {
    to_pretty_json(json!({
        "type": if existed { "update" } else { "create" },
        "filePath": path.to_string_lossy(),
        "summary": summary,
    }))
}

pub(crate) fn run_write_docx(input: &WriteDocxInput) -> Result<String, String> {
    if !input.path.to_ascii_lowercase().ends_with(".docx") {
        return Err("Path must end with .docx".to_string());
    }
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let existed = path.exists();
    let letter = input
        .page_size
        .as_deref()
        .is_some_and(|size| size.eq_ignore_ascii_case("letter"));
    documents::write_docx(&path, &input.markdown, input.title.as_deref(), letter)?;
    let kb = std::fs::metadata(&path).map_or(0, |m| m.len() / 1024);
    document_write_result(
        &path,
        existed,
        &format!(
            "{} {} ({kb} KB).",
            if existed { "Overwrote" } else { "Created" },
            path.display()
        ),
    )
}

pub(crate) fn run_write_pptx(input: &WritePptxInput) -> Result<String, String> {
    if !input.path.to_ascii_lowercase().ends_with(".pptx") {
        return Err("Path must end with .pptx".to_string());
    }
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let slides = input
        .slides
        .iter()
        .map(|slide| {
            let image = slide
                .image
                .as_deref()
                .map(|image| {
                    let root = tool_workspace(image, false)?;
                    document_path_in_workspace(image, &root, false)
                })
                .transpose()?;
            Ok(documents::SlideSpec {
                title: slide.title.clone(),
                bullets: slide.bullets.clone(),
                table_headers: slide.table_headers.clone(),
                table_rows: slide.table_rows.clone(),
                image,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    let existed = path.exists();
    let count = documents::write_pptx(
        &path,
        input.title.as_deref(),
        input.subtitle.as_deref(),
        &slides,
    )?;
    document_write_result(
        &path,
        existed,
        &format!(
            "{} {}: {count} slide(s).",
            if existed { "Overwrote" } else { "Created" },
            path.display()
        ),
    )
}

pub(crate) fn run_write_xlsx(input: &WriteXlsxInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, true)?;
    let path = document_path_in_workspace(&input.path, &workspace, true)?;
    let edit = documents::XlsxEdit {
        sheet: input.sheet.clone(),
        cells: input
            .cells
            .iter()
            .map(|(address, value)| (address.clone(), value.clone()))
            .collect(),
        rows: input.rows.clone(),
        start_cell: input.start_cell.clone(),
        bold_first_row: input.bold_first_row.unwrap_or(false),
        delete_sheet: input.delete_sheet.clone(),
    };
    let summary = documents::write_xlsx(&path, &edit)?;
    document_write_result(
        &path,
        !summary.created,
        &format!(
            "{} {}: wrote {} cell(s) on sheet '{}'.",
            if summary.created {
                "Created"
            } else {
                "Updated"
            },
            path.display(),
            summary.cells_written,
            summary.sheet
        ),
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_write_file(input: WriteFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, true)?;
    require_file_seen(&input.path)?;
    let output =
        write_file_in_workspace(&input.path, &input.content, &workspace).map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_edit_file(input: EditFileInput) -> Result<String, String> {
    let workspace = tool_workspace(&input.path, false)?;
    require_file_seen_for_edit(&input.path, &input.old_string)?;
    let output = edit_file_in_workspace(
        &input.path,
        &input.old_string,
        &input.new_string,
        input.replace_all.unwrap_or(false),
        &workspace,
    )
    .map_err(io_to_string)?;
    note_file_seen(&input.path);
    to_pretty_json(output)
}

/// Files the model has read (or written) in this process, keyed by
/// canonical path, as Claude Code does: `write_file` and `edit_file` refuse
/// an existing file it has not read, or one that changed since, so it does
/// not rewrite code it has not seen or clobber the user's changes.
pub(crate) fn seen_files() -> &'static Mutex<HashMap<PathBuf, FileStamp>> {
    static SEEN: OnceLock<Mutex<HashMap<PathBuf, FileStamp>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The canonical path and stamp of an existing file; `None` when `path` is
/// not a file (a new one may be created without reading anything).
pub(crate) fn file_stamp(path: &str) -> Option<(PathBuf, FileStamp)> {
    let path = runtime::expand_home(path);
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let path = path.canonicalize().ok()?;
    let meta = std::fs::metadata(&path)
        .ok()
        .filter(std::fs::Metadata::is_file)?;
    Some((path, (meta.len(), meta.modified().ok())))
}

pub(crate) fn note_file_seen(path: &str) {
    if let Some((path, stamp)) = file_stamp(path) {
        seen_files()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(path, stamp);
    }
}

pub(crate) fn require_file_seen(path: &str) -> Result<(), String> {
    match file_seen_state(path) {
        SeenState::Seen => Ok(()),
        SeenState::Changed(canonical) => Err(refusal_with_contents(
            path,
            &format!(
                "{} changed since you last read it (the user, a formatter or a command changed it).",
                canonical.display()
            ),
        )),
        SeenState::Unread(canonical) => Err(refusal_with_contents(
            path,
            &format!(
                "{} exists but you have not read it with read_file yet. Output of cat or other bash commands does not count.",
                canonical.display()
            ),
        )),
    }
}

/// [`require_file_seen`] for `edit_file`: a file never read with
/// `read_file` may still be edited when `old_string` is in it exactly, as
/// the text being replaced is then exactly what the model saw (by `cat`,
/// say). A model that had read a file with `cat` wrote a 3,000-token edit,
/// was refused, and lost the edit to the compaction that followed. A file
/// changed since it was read is still refused.
pub(crate) fn require_file_seen_for_edit(path: &str, old_string: &str) -> Result<(), String> {
    if let SeenState::Unread(canonical) = file_seen_state(path) {
        if !old_string.is_empty()
            && std::fs::read_to_string(&canonical)
                .is_ok_and(|contents| contents.contains(old_string))
        {
            return Ok(());
        }
    }
    require_file_seen(path)
}

pub(crate) fn file_seen_state(path: &str) -> SeenState {
    let Some((canonical, stamp)) = file_stamp(path) else {
        return SeenState::Seen;
    };
    let seen = seen_files()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&canonical)
        .copied();
    match seen {
        Some(seen) if seen == stamp => SeenState::Seen,
        Some(_) => SeenState::Changed(canonical),
        None => SeenState::Unread(canonical),
    }
}

/// `reason`, then the file's current text (as read_file numbers it), which
/// counts as reading it: the model can redo the change at once instead of
/// spending a step (and, on a small window, its context) on a read.
pub(crate) fn refusal_with_contents(path: &str, reason: &str) -> String {
    let Some((canonical, _)) = file_stamp(path) else {
        return reason.to_string();
    };
    let Ok(contents) = std::fs::read_to_string(&canonical) else {
        return format!("{reason} Read it with read_file, then make the change again.");
    };
    let total = contents.lines().count();
    let mut shown = String::new();
    let mut lines = 0;
    for (number, line) in contents.lines().enumerate() {
        if lines == REFUSAL_CONTENT_LINES || shown.len() + line.len() > REFUSAL_CONTENT_CHARS {
            break;
        }
        shown.push_str(&format!("{}\t{line}\n", number + 1));
        lines += 1;
    }
    note_file_seen(path);
    let rest = if lines < total {
        format!(" Lines 1-{lines} of {total} are below; read_file with an offset shows the rest.")
    } else {
        String::new()
    };
    format!(
        "{reason} Its current text is below and now counts as read: make the change again against it, \
         copying old_string exactly (without the line numbers).{rest}\n\n{shown}"
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_glob_search(input: GlobSearchInputValue) -> Result<String, String> {
    // Without a search path, an absolute pattern (`/etc/*.conf`) sets the scope.
    let scope = input.path.as_deref().unwrap_or_else(|| {
        if Path::new(&input.pattern).is_absolute() {
            &input.pattern
        } else {
            "."
        }
    });
    let workspace = tool_workspace(scope, true)?;
    to_pretty_json(
        glob_search_in_workspace(&input.pattern, input.path.as_deref(), &workspace)
            .map_err(io_to_string)?,
    )
}

#[allow(clippy::needless_pass_by_value)]
pub(crate) fn run_grep_search(input: GrepSearchInput) -> Result<String, String> {
    let workspace = tool_workspace(input.path.as_deref().unwrap_or("."), false)?;
    to_pretty_json(grep_search_in_workspace(&input, &workspace).map_err(io_to_string)?)
}
