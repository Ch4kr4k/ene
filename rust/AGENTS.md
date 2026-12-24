# AGENTS.md — rust/ workspace

## OVERVIEW

Virtual Cargo workspace (resolver 2, edition 2021) housing 16 crates that compose the `ene` CLI and supporting services.

## STRUCTURE

| Crate | Kind | Purpose |
|---|---|---|
| `rusty-claude-cli` | bin (`ene`) | The `ene` binary: argument parsing (`cli_args.rs`) over `ene-tui`, plus the black-box tests. Package name ≠ binary name. |
| `ene-tui` | lib | The command line and terminal UI: argument parsing, subcommands, REPL, rendering, input, desktop/ACP agent. |
| `ene-session` | lib | One chat without a terminal, shared by the REPL, the web app and editors: `Chat` (`chat.rs`: session, runtime, settings), its turns (`turns.rs`), tool execution and what the model gets back, MCP state, hooks, fallbacks, system prompt. It reaches the user only through the `FrontEnd` trait (`front_end.rs`), implemented by `terminal.rs` and `desktop_agent.rs` in `ene-tui` |
| `ene-analog` | lib+bin | Alternate entry point; depends on api + runtime only. |
| `ene-rag-service` | bin | RAG service. Only crate with `[features]` (`qdrant-index`). |
| `mock-anthropic-service` | lib+bin | Mock Anthropic Messages API. Prints `MOCK_ANTHROPIC_BASE_URL`. Dev-dep for CLI and analog tests. |
| `runtime` | lib | Core: sessions, permissions, MCP, conversation loop, snapshots, background jobs, turn key watcher. 50 modules. |
| `api` | lib | Provider clients: Anthropic, OpenAI-compat (xAI, OpenAI, DashScope, Ollama). |
| `tools` | lib | 60-tool surface area. Depends on `commands` and `documents` (not vice versa). |
| `documents` | lib | Office/PDF/notebook reading; `.docx`/`.pptx` writing, `.xlsx` editing. No internal deps. |
| `commands` | lib | 57 slash-command specs (parsing, help). REPL-only handlers live in the CLI's `repl_commands.rs`. |
| `plugins` | lib | Plugin manifest and lifecycle. |
| `telemetry` | lib | Request identity + analytics sinks. |
| `ene-web` | lib | `ene --web`: the chat app served to a browser (axum + SSE, server-side Markdown/syntect/mermaid, token-cookie access). Linked into `ene`. |
| `ene-desktop` | lib | Chat-app core behind `ene-web` (agents, sessions, store, Settings, scheduled tasks). |
| `deprecated` | excluded | Retired code (its README lists it). Not a workspace member: never built, linted or tested. |

Dependency direction: `rusty-claude-cli` → `ene-tui` → `ene-session`/`ene-engine`/`ene-web`/tools/commands/runtime/api/plugins. `tools` → `commands`, `documents`. `api` → `runtime`. See `../ARCHITECTURE.md` for the request lifecycle.

## WHERE TO LOOK

- **Parity testing**: `mock_parity_scenarios.json` at workspace root, loaded via `CARGO_MANIFEST_DIR/../../mock_parity_scenarios.json`. Scripts in `scripts/` (`run_mock_parity_harness.sh`, `run_mock_parity_diff.py`).
- **CI**: `.github/workflows/rust-ci.yml` (fmt, clippy, test, docs, Windows smoke) and `release.yml` (v* tag builds for linux-x64/macos-arm64/windows-x64).
- **Committed test fixtures**: `.ene-agents/`, `.omc/`, `.sandbox-home/` are checked-in harness dotdirs.
- **Docs**: `PARITY.md`, `TUI-ENHANCEMENT-PLAN.md` (historical), `README.md` alongside this file; `../ARCHITECTURE.md` and `../MANUAL.md` at the repo root.
- **Install**: `../scripts/install-local.sh` builds release and installs `ene` to `~/.local/bin`.

## CONVENTIONS

Workspace lints (all crates opt in via `[lints] workspace = true`):
- `unsafe_code` = **forbid**. No exceptions.
- clippy `all` = warn, `pedantic` = allow. Explicitly allowed: `module_name_repetitions`, `missing_panics_doc`, `missing_errors_doc`.

No `rustfmt.toml` or `clippy.toml`. Stock defaults only.

TUI rule: formatting fns take `&mut impl Write` where practical. The REPL editor (`input.rs`), streaming renderer (`render.rs`) and turn status line (`turn_keys.rs`) do write ANSI sequences directly; keep new terminal code within those modules.

Library crates don't carry the `ene-` prefix. Binary crates do (except legacy `rusty-claude-cli`).

Workspace version is `0.1.3`, `publish = false`, MIT license.

No rust-toolchain file, no MSRV. CI pins `dtolnay/rust-toolchain@stable`.

## ANTI-PATTERNS

- Don't run `cargo fmt --manifest-path rust/Cargo.toml` from the repo root. Use `../scripts/fmt.sh` instead.
- Don't add `unsafe` code. The lint is set to `forbid`, not `deny`. You can't `#[allow]` it.
- Don't create dependencies from `commands` → `tools`. The arrow goes `tools` → `commands`.
- Don't scatter terminal escape handling outside `input.rs`, `render.rs` and `turn_keys.rs`.
- Don't add features to crates other than `ene-rag-service` without good reason; the workspace is feature-lean by design.

## COMMANDS

All run from `rust/`:

```sh
# Format (check only)
../scripts/fmt.sh --check

# Format (apply)
../scripts/fmt.sh

# Lint (strict, matches what you should pass before pushing)
cargo clippy --workspace --all-targets -- -D warnings

# Test
cargo test --workspace

# Build specific binary
cargo build -p rusty-claude-cli
cargo build -p ene-analog
cargo build -p ene-rag-service
cargo build -p mock-anthropic-service
```

Note: CI clippy runs without `-D warnings`, so the local check above is stricter than the gate. It currently fails on pre-existing lints in `rusty-claude-cli`; don't add new ones.
