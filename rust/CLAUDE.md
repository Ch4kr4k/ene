# CLAUDE.md

This file provides guidance to Ene when working with code in this repository.

## Detected stack
- Languages: Rust.
- Frameworks: none detected from the supported starter markers.

## Verification
- From the repository root, run Rust formatting with `scripts/fmt.sh` (or `scripts/fmt.sh --check` for CI-style checks). From this `rust/` directory, the equivalent command is `../scripts/fmt.sh`. Root-level `cargo fmt --manifest-path rust/Cargo.toml` is not the supported formatting command.
- From this `rust/` directory, run Rust verification with `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.
- The workspace is clean under `-D warnings`; add no new lints. Unit tests of `ene-tui/src/lib.rs` and `tools/src/lib.rs` are in the sibling `tests.rs`. For quick loops use `cargo test -p <crate>` (REPL, editor and renderer tests: `cargo test -p ene-tui --lib`).

## Where things are
- `crates/rusty-claude-cli` builds the `ene` binary: argument parsing (`cli_args.rs`) over `crates/ene-tui`: `lib.rs` (startup, `run()`; areas split into sibling modules, see its AGENTS.md), `input.rs` (line editor), `render.rs` (streaming markdown), `repl_commands.rs` (REPL-only slash commands).
- `crates/ene-engine` runs every turn (Infinity runtime; guards in `guards.rs`/`reply.rs`); `crates/runtime` holds sessions (`conversation.rs`), the guard helpers (`turn_guards.rs`), permissions, prompt assembly, snapshots and background jobs. The turn-time key watcher is `crates/ene-tui/src/turn_keys.rs`.
- `crates/api` holds provider clients and the HTTP layer; `crates/tools` the tool registry; `crates/documents` Office/PDF/notebook I/O.
- See `AGENTS.md` here and in each crate, and `../ARCHITECTURE.md` for the full picture. User-facing behavior is documented in `../MANUAL.md`; keep it in sync.

## Working agreement
- Prefer small, reviewable changes and keep generated bootstrap files aligned with actual repo workflows.
- Keep shared defaults in `.ene.json`; reserve `.ene/settings.local.json` for machine-local overrides.
- Do not overwrite existing `CLAUDE.md` content automatically; update it intentionally when repo workflows change.
