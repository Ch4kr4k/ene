# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Detected stack
- Languages: Rust (canonical `rust/` workspace); Python stdlib for the scripts in `scripts/` and their tests in `tests/`.
- Frameworks: none detected from the supported starter markers.

## Verification
- Formatting from repo root: `scripts/fmt.sh --check` (apply with `scripts/fmt.sh`). Do not run `cargo fmt --manifest-path rust/Cargo.toml`.
- From `rust/`: `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace`.
  - The workspace is clean under `-D warnings` (since 2026-11-03); keep it that way. CI runs the same command (since 2026-12-12) and fails on any warning.
  - The Rust version is pinned in `rust-toolchain.toml` (1.100.1); the workflows pin the same one. Bump both together and fix what the new clippy finds.
  - `.github/workflows/audit.yml` runs `cargo audit` weekly and when dependencies change; advisories that cannot affect ene are listed, with the reason, in `rust/.cargo/audit.toml`.
  - Workflow actions are pinned to commit SHAs (a tag can move); keep the version in the comment beside each.
  - CI's test job installs `bubblewrap` and `ripgrep`: tests run shell commands in ene's sandbox.
  - Unit tests of `ene-tui/src/lib.rs` and `tools/src/lib.rs` live in the sibling `tests.rs` (`mod tests;`).
  - Faster loops: `cargo test -p <crate>`, e.g. `cargo test -p ene-tui --lib` for REPL/editor tests.
- Python side: `python -m unittest discover -s tests` (eval, harness, session-mining and roadmap scripts).

## Repository shape
- `rust/` contains the Rust workspace (16 crates, plus `crates/deprecated`: retired code the workspace excludes, never compiled) and the `ene` binary (crate `rusty-claude-cli`, which parses the arguments; the rest is the `ene-tui` library). See `ARCHITECTURE.md` for the crate map and request lifecycle.
- The Python porting workspace (`src/`) was archived on 2026-12-12; it is in git history before that date.
- `docs/` holds topic guides and g0XX gate verification maps; `scripts/` holds fmt, install and roadmap helpers.
- Hierarchical `AGENTS.md` files (root, `rust/`, each main crate) carry per-area code maps and conventions; read the nearest one before editing.

## Documentation map
- `MANUAL.md`: user manual for the interactive CLI (keys, permissions, slash commands, undo, settings, troubleshooting).
- `PROVIDERS.md`: provider setup and switching (routing rules, keys, Ollama vs cloud).
- `ARCHITECTURE.md`: crates, request lifecycle, interrupts, providers, permissions, state on disk.
- `USAGE.md`: task-oriented command and flag reference; `rust/README.md`: crate-level details.
- When you change user-visible behavior (keys, slash commands, settings, env vars, permission rules), update `MANUAL.md`, plus `ARCHITECTURE.md` if the design moved.

## Working agreement
- Prefer small, reviewable changes and keep generated bootstrap files aligned with actual repo workflows.
- Keep shared defaults in `.ene.json`; reserve `.ene/settings.local.json` for machine-local overrides.
- Do not overwrite existing `CLAUDE.md` content automatically; update it intentionally when repo workflows change.
