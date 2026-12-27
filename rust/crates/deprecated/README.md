# deprecated

Retired ene code, kept for reference. `rust/Cargo.toml` lists this crate under
`exclude`, so `cargo build`, `clippy`, `test` and `fmt` in the workspace, CI and
the install scripts never touch it, and its dependencies (iced, rfd, GTK) are
not in `rust/Cargo.lock`. It is not kept working: it can fall behind the crates
it uses.

| Code | What it was | Replaced by | Retired |
|---|---|---|---|
| `src/desktop_window/`, `ene-desktop.desktop` | The iced desktop window (binary `ene-desktop`, feature `gui`, `install-ene.sh --desktop`) | `ene --web` (crate `ene-web`) | 2026-12-24 |
| `src/x11.rs`, `src/lib.rs` | The `X11` desktop-control tool (cargo feature `x11`) and its description and input schema | `Browser` for web pages; nothing for other windows (X11 tools do nothing useful on Wayland) | 2026-12-24 |
| `src/com.rs` | The `COM` tool: Windows applications through a PowerShell session, with its description, input schema and one-line summary | Nothing; ene is used on Linux only | 2026-12-25 |
| `src/social/` | The `SocialMedia` tool: saved the images and videos of Instagram, Facebook and Pinterest posts through the sites' own web APIs, with its description and input schema | Nothing; `Browser` and `Download` work for single files | 2026-12-27 |
| `src/compat_harness.rs` | Crate `compat-harness`: read command and tool lists from the upstream TypeScript sources, with the `CommandRegistry`/`ToolRegistry` types only it used | Nothing; no crate depended on it | 2026-12-24 |
| `src/lane_completion.rs` | `tools::lane_completion`: mark a lane completed from its agent's output | Nothing; never called | 2026-12-24 |
| `src/lane_tracking.rs` | Nudge and roadmap types of `runtime/src/lane_events.rs` | Nothing; never used | 2026-12-24 |
| `src/provider_capabilities.rs` | Provider capability table and request diagnostics of `api/src/providers/mod.rs` | `api::provider_diagnostics_for_model` | 2026-12-24 |

The window's non-GUI core is still in use: it is the library `ene-desktop`,
which `ene --web` is built on.

To try the old code anyway: `cargo build --manifest-path
rust/crates/deprecated/Cargo.toml` (needs GTK 3).

To retire more code: move it here, remove it from its crate (with its features
and dependencies), and add a row above.
