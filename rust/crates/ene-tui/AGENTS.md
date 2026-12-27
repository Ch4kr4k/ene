# AGENTS.md — ene-tui (the `ene` command line and terminal UI)

## OVERVIEW

Library behind the `ene` binary (~25 subcommands); crate `rusty-claude-cli` parses the arguments and calls `ene_tui::cli_main()`. Wires together api, runtime, tools, commands, plugins; terminal via crossterm/syntect (custom line editor, no rustyline). Hand-rolled arg parser (no clap).

## MODULE MAP

The chat itself (state, turns, tools, MCP, prompts) is in `../ene-session`; `LiveCli` wraps its `Chat` and derefs to it.

`lib.rs` (~3,500 lines) keeps startup, argument helpers, `run()` and the
small shared helpers; everything else lives in sibling modules. Find things by name (`grep -n "fn name"`),
not by line number.

| File | What is there |
|---|---|
| `lib.rs` | Provenance/model types, error taxonomy (`classify_error_kind`), `cli_main()` (error envelope only), `run()` (one flat match over `CliAction`), model-alias and permission-mode helpers, `LiveCli`'s struct, `print_help` |
| `doctor.rs` | `ene doctor`: `check_*_health`, `DoctorReport`; setup, worker state, MCP serve |
| `manifests.rs` | dump-manifests, bootstrap plan, `--print-system-prompt`, version |
| `resume.rs`, `resume_commands.rs` | `ene --resume` and the slash commands run against a resumed session |
| `workspace_status.rs`, `preflight.rs`, `status.rs` | Memory files, binary provenance, boot preflight, git/tmux state; `/status` and `/sandbox` |
| `session_hooks.rs` | The REPL's side of `ene_session::session_hooks`: idle notifications, Stop-hook rounds, showing messages from other sessions |
| `terminal.rs` | The terminal as the chat's `ene_session::front_end::FrontEnd`; `front()` is the one in use. Reach the user through it, not by asking whether the desktop agent runs |
| `session_view.rs` | A copy of the session for commands that run during a turn |
| `stream_json.rs` | `--output-format stream-json` |
| `side_questions.rs` | `/btw` during a turn, instruction-file watching, time notices |
| `model_reports.rs` | Model list/picker, fallback setting, model/permissions/cost/compact reports |
| `turn_checks.rs` | Broad-cwd policy, stale base, LeanGate rounds, image checks |
| `repl.rs` | `run_repl`, @-mentions, turn error hints |
| `live_cli.rs` | `LiveCli` constructor, runtime rebuilds, `handle_repl_command` dispatcher |
| `sessions.rs` | Managed sessions on disk |
| `help.rs`, `command_reports.rs`, `export.rs` | Help topics; config/memory/init/diff/history reports; `/export` |
| `runtime_build.rs` | `/plugins` payloads and install approval, internal-prompt progress (building runtimes: `ene-session`) |
| `approval_request.rs` | What an approval prompt shows for a call |
| `mcp_sign_in.rs` | Browser sign-in and `mcp login`/`logout` |
| `tool_display.rs` | Terminal formatting of tool calls and results |
| `action.rs`, `args.rs` | `CliAction`, what `ene` can be asked to do; what the parser in `../rusty-claude-cli/src/cli_args.rs` uses of this crate |
| `live_turn.rs` | `LiveCli` turns: `run_turn` (checkpoint, LeanGate rounds, image check) around `run_turn_inner` (an engine turn), one-shot prompt modes, prompt-backed commands (`/bughunter`, `/commit`, `/pr`, …) |
| `live_session.rs` | `LiveCli` state: persist/resume/clear sessions, `set_model`, `set_permissions`, `rebuild_runtime`, the status line (`refresh_footer_status`), `/session` and `/plugins` actions |
| `live_reports.rs` | `LiveCli`'s read-only reports: `/status`, `/history`, `/sandbox`, `/cost`, `/config`, `/memory`, `/agents`, `/mcp`, `/skills`, `/plugins`, `/diff`, `/version` |
| `live_engine.rs` | The REPL's turn on the engine and its view (`TurnView`), side-prompt turns, a resumed conversation redrawn |
| `turn_keys.rs`, `turn_keys/` | `TurnKeyWatcher` (Esc → abort signal, type-ahead, queued prompts, scroll keys), full-screen view (`turn_keys/screen.rs` session/relay/draw thread, `turn_keys/vt.rs` cell emulator), the inline block under the output (`turn_keys/live.rs`: stdout/stderr relayed through a pipe; animated activity row + input box + status line; activity API `begin_model_request`/`note_text`/`note_reasoning`/`begin_tool`/`end_tool`), `pause()` guard for prompts that read the keyboard mid-turn. `tools` pauses it through `tools::set_keyboard_pause` |
| `menus.rs` | Menus for slash commands typed without their argument. A menu row is a command line (`/effort high`) that runs like a typed one; add new choices there, not in the handlers |
| `settings_screen.rs` | The settings screen (`/config`, `/status`, `/usage`, `/stats` at the prompt): tabs, keys, the Config rows clicks, the Config rows (add new settings in `SessionView::settings`). During a turn it runs on its own thread (`show_during_turn`) with a keyboard it must give back when wanted (`turn_keys::borrow`); without a terminal or full-screen view the text reports in `session_view.rs` are used |
| `usage_stats.rs` | Its Stats tab: calendar, tokens-per-day chart, totals, from the usage log and saved sessions |
| `usage_graph.rs` | The graphs under `/usage`: context per model call, tokens per day and per model from every saved session. |
| `permission_prompt.rs` | `CliPermissionPrompter`: `[y]es / [a]lways … / [N]o`, session approvals keyed by `bash_approval_key` |
| `tests.rs` | `lib.rs`'s unit tests (`mod tests;`); smaller test modules stay at the end of `lib.rs` |

Modules `use crate::*;` (or `use super::*;`), and `lib.rs` re-exports each
split-out module with `pub use module::*`, so any helper is reachable from
any module; items, fields and methods used across modules are `pub(crate)`.

## CONVENTIONS

- Every subcommand supports `--output-format text|json`, env-overridable.
- `raw_args_request_json_output` pre-scans argv before parsing to suppress stderr config warnings in JSON mode.
- Dual renderers for each output path: human text + structured `*_json`.
- Unknown flags/typos get levenshtein-distance suggestions.
- Comments carry issue numbers (#824, #146, etc.) when tracking known problems.
- `main()` is only the error envelope. All real work happens in `run()`.
- Error output always includes `status`, `error_kind`, `action`, `hint`, `exit_code` fields.
- `classify_error_kind` maps message prefixes to snake_case kind tokens.
- JSON errors go to stdout, text errors to stderr.
- Sibling modules:
  - `input.rs`: `LineEditor` in crossterm raw mode: markdown highlighting, multi-line input and paste placeholders, `/` command menu, Tab completion of `/commands` and `@paths`, history in `~/.ene/history.jsonl`, Ctrl+C clear / double-press exit. Unit-tested through `handle_key`.
  - `render.rs`: streaming markdown (word-by-word text, highlighted code, buffered tables), tool lines and diffs, thinking animation (suppressed when the REPL activity row is shown), themes (dark, light, solarized-dark, solarized-light, tokyo-night, none), `MarginWriter` (margins + ANSI-aware word wrap; route new user-facing output through it or `print_with_margins`).
  - `repl_commands.rs`: REPL-only slash commands (undo/rewind checkpoints, plan, effort, usage, context, tasks, files, copy, paste, image, theme, retry, add-dir, rename, prompt-backed reviews).
  - `ask.rs`: interactive `AskUserQuestion` picker (recommended option first, numbers, checkboxes for `multi_select`, "Type something else…" row, Esc cancels; key handling in `Picker::handle_key` is unit-tested). `CliToolExecutor::execute` intercepts the tool when output is shown; the `tools` crate keeps a plain fallback that never blocks without a terminal.
  - `init.rs`, `setup_wizard.rs` (`ene setup`).
- Ctrl+C: during a turn it sets the same abort signal as Esc (stops the stream); outside a turn the REPL-wide handler ignores it; at the prompt it is a key event. Never reintroduce a path where SIGINT kills the REPL.
- User-visible REPL behavior is documented in `../../../MANUAL.md`; update it with key, command or prompt changes.
- `build.rs` injects `GIT_SHA`, `RUSTC_VERSION`, `GIT_DIRTY` via `cargo:rustc-env`.

## ANTI-PATTERNS

- File opens with crate-wide `#![allow(...)]` suppressing 13 lints including `dead_code` and `unused_imports`. Legacy. Do NOT extend this list.
- 9+ functions carry `#[allow(clippy::too_many_lines)]`. Tolerated, not license for more.
- Package/bin name mismatch: the `ene` binary comes from crate `rusty-claude-cli`, which holds only argument parsing; the rest is here. Watch for this in paths and test macros.

## TESTS

Unit tests: `cargo test -p ene-tui --lib`. The black-box tests live in `../rusty-claude-cli/tests/`, where Cargo provides the binary. They spawn `env!("CARGO_BIN_EXE_ene")` in unique temp dirs (AtomicU64 counter).

| File | What it covers |
|---|---|
| `output_format_contract.rs` | ~105 tests pinning `kind`/`status`/`action` JSON contract for EVERY subcommand. Must update when adding/changing any command output. 5,986 lines. |
| `resume_slash_commands.rs` | Resume and slash-command behavior |
| `cli_flags_and_config_defaults.rs` | Flag parsing, config file defaults |
| `compact_output.rs` | Compact output mode |
| `compact_repl_panic.rs` | Nested-runtime panic regression |
| `mock_parity_harness.rs` | Scenario-driven tests against mock-anthropic-service, driven by `rust/mock_parity_scenarios.json` |
