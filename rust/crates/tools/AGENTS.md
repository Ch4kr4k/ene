# AGENTS.md — rust/crates/tools

## OVERVIEW

Single-crate tool surface: registry, ~60 tool specs, permission-gated dispatch, all implementations. Office/PDF/notebook formats are delegated to the `documents` crate. Find things by name (`grep -n "fn name" src/*.rs`), not by line number.

## MODULE MAP

Each family of tools has a module that holds everything about them: `specs()`
(name, description, schema, permission), `execute()` (dispatch by name; `None`
for a tool of another module), the serde input structs and the code. `lib.rs`
keeps the registry, `mvp_tool_specs()` (the list of `specs()`) and
`execute_tool_with_enforcer()` (the list of `execute()`).

The modules in the first part of the table start with `use super::*;` and
their items are re-exported from `lib.rs` (`pub use module::*`), so code moves
between them without changing callers.

| File | What is there |
|---|---|
| `lib.rs` | `ToolSpec`, `GlobalToolRegistry`, `canonical_allowed_tool_name`, `normalize_allowed_tools`, the two lists, the permission check helpers |
| `files.rs` | read/write/edit, documents, glob, grep; read-before-write tracking |
| `workspace.rs` | workspace roots (`add_workspace_root`), the permission a path needs, `~` expansion |
| `shell.rs` | bash, BashOutput, KillShell, PowerShell; what permission a command needs; test timeouts |
| `web.rs` | WebFetch / WebSearch: HTTP client, private-host checks, readable text, search providers |
| `todo_skill.rs` | TodoWrite store, Skill lookup across skill roots |
| `agent.rs` | Agent jobs and `SubagentRunner` (`set_subagent_runner`, `run_subagent_tool`), lane summaries |
| `tool_search.rs` | ToolSearch and the deferred tools |
| `session_tools.rs` | NotebookEdit, Sleep, Brief, Config, plan mode, StructuredOutput, REPL |
| `ask_user.rs` | AskUserQuestion on the terminal |
| `tasks.rs` | tasks, workers, teams, cron and their registries |
| `mcp_tools.rs` | MCP resources, tools and sign-in, RemoteTrigger, TestingPermission |
| `git_tools.rs` | GitStatus, GitDiff, GitLog, GitShow, GitBlame |
| `embedded/` | firmware without a board (`elf.rs`, `svd.rs`, `mod.rs`) and, apart from it, the board (`device.rs`); `testdata/` has the sample image and how it was built |
| `tests.rs` | unit tests (`mod tests;`) |
| other modules | one per tool or service: `apply_patch`, `browser`, `download`, `lsp_tool`, `github`, `huggingface`, `code_search`, `pty_tool`, … |

## ADDING A TOOL

1. In the module of its family (or a new one): add a `ToolSpec` to `specs()`, an arm to `execute()`, a serde struct for the input, and the code.
2. A new module also goes in both lists in `lib.rs`. The order of `mvp_tool_specs()` is the order the model sees: add at the end, since moving a tool empties prompt caches.
3. Permission: `required_permission` in the spec is checked before dispatch. When it depends on the input (a path, a command), `execute()` also takes the enforcer and calls `maybe_enforce_permission_check_with_mode` before doing anything.
4. Add tests in `tests.rs` (or the tool module's own `mod tests`). Follow BDD naming: `given_x_when_y_then_z`. `every_defined_tool_has_a_handler` fails if step 2 was forgotten.

## CONVENTIONS

- **Tool boundary signature**: `Result<String, String>`. Always.
- **Tool naming**: snake_case for file/shell tools, PascalCase otherwise. `canonical_allowed_tool_name` normalizes aliases.
- **State**: OnceLock registries for global singletons. JSON state files under config dirs for persistence.
- **Input validation**: reject empty strings for todos, descriptions, prompts, messages, code. ~12 validation sites across the runner modules. Keep that contract.
- **Test naming**: BDD style (`given_x_when_y_then_z`).
- **Env-mutating tests**: acquire `env_lock()` mutex first.
- **Dependencies**: runtime, api, plugins, commands, documents, reqwest(blocking), aspect-*, tokio.
- **Paths**: file tools expand a leading `~` and may reach paths outside the workspace; whether such a call runs is the permission policy's job (writes outside the cwd need approval). `/add-dir` roots (`add_workspace_root`) widen the workspace.
- **Background bash**: `run_in_background: true` registers the process with `runtime::global_background_jobs()`; `BashOutput`/`KillShell` read and stop it.

## ANTI-PATTERNS

- **Don't add more `#[allow(clippy::...)]` suppressions.** ~50 `needless_pass_by_value` and several `too_many_lines` allows exist as legacy debt. Don't extend.
- **Don't skip input validation.** Empty-string rejection is a contract across all user-facing text fields.
- **Don't grow `lib.rs` again.** It holds the registry and the two lists; definitions and code go in the module of the tool's family.
- **Don't duplicate tool names.** The canonical name mapping already handles aliases.
- **Don't bypass `enforce_permission_check`.** Every tool dispatch goes through permission gating. No exceptions.

## API TOOLS

- `github.rs`: `GitHub` (read-only) and `GitHubWrite` (full access) over the REST API with reqwest; token from `GITHUB_TOKEN`/`GH_TOKEN`/`gh auth token`. Results are compact text lines, not raw JSON.
- `huggingface.rs`: `HuggingFace` (read-only) over the Hub API; token from `HF_TOKEN`/`HUGGING_FACE_HUB_TOKEN`/`$HF_HOME/token`. Downloads go through the `Download` tool using the `resolve/` URLs it prints.
- Live check (network): `cargo test -p tools --lib live_hub -- --ignored --nocapture`.
