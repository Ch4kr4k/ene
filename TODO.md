# TODO

## Ene desktop app (window deprecated 2026-12-23)

`ene --web` replaced the iced window, whose code is kept, not compiled,
in `rust/crates/deprecated`. What follows is history.

**Built (2026-10-17):** `crates/ene-desktop` + `ene desktop-agent`, with a
custom JSON-lines protocol instead of ACP (see MANUAL "Desktop app" and
ARCHITECTURE "Desktop app"). Since then: Solarized theme, chat/terminal tabs,
multi-delete, incognito, collapsible sidebar, highlighted code, images,
Settings (skills, MCP, tools, scheduled tasks, notifications). Done
2026-11-24: edits shown as unified diffs, scheduled tasks while the app is
closed (systemd user timer → `ene-desktop --run-due-tasks`); attached
images already reached the model (and now reach text-only models as
`visionModel` descriptions). Done 2026-12-12: ACP for Zed (`ene acp serve`, MANUAL "Editors (ACP)"). Still open: a WebSocket gateway.

Original plan:

A native desktop window for ene, launched with `ene desktop` and from an
app-launcher entry (`.desktop` file + icon in `~/.local/share/applications`;
the session runs dwm, so it shows up in rofi/dmenu-style launchers).

Design (agreed 2026-10-16):

- **Backend: ene as an ACP agent.** Implement the stubbed `ene acp`
  (Agent Client Protocol, JSON-RPC over stdio): sessions, streamed text,
  tool-call updates, permission requests (from ene's approval prompts),
  cancel (ene's interrupt), model list and switching. The app runs
  `ene acp` as a child process, so the REPL, settings, sandbox,
  permissions, sessions and `/model` routing stay shared. Zed can host it
  too, which is the first test before any GUI exists.
- **Front end: Iced** (pure Rust, native window, wgpu), as a new crate in the
  workspace. Rejected: Tauri/Dioxus (WebKitGTK compile, 200-400 MB per
  window), egui (weak text selection for long chats), GPUI (unstable API),
  Slint (form-oriented).
- **Layout:** session sidebar; chat with streamed markdown, collapsible
  tool-call rows and diffs (reuse `diff_view` / `line_diff`); inline
  permission cards (Allow once / Always / Deny); prompt editor; status bar
  with model picker (local + API), context use, tok/s, llama-gpu health
  (`llama-gpu-switch status`) and Stop.
- **Machine access:** same as the terminal ene; an access-level picker
  (sandboxed / ask for destructive / full access) maps to the existing
  settings.
- **Later:** if several clients must share one live session or remote access
  is wanted, move from ACP over stdio to a small WebSocket gateway (as Hermes
  Desktop does). Screen control (xdotool + screenshots) would need a vision
  model.

Order: ACP server, then the Iced app (chat, input, approvals, status bar),
then polish (diffs, session resume, `ene desktop` command, launcher entry).

## Harnyx-style harness optimization (later)

Added 2026-10-19, deferred on purpose. An optimization loop around ene's
harness rather than the model: mine batches of failed tasks, have an
"engineer" model propose an executable patch to one of four lifecycle hooks
(initialize context, hint before a decision, validate/rewrite/veto an
action, recover after feedback), run the patch in a sandbox, rerun the same
tasks, and keep it only if task success measurably improves.

Prerequisites before starting:

- A repeatable task suite with automatic pass/fail checks. **Started
  2026-11-24:** `evals/` (six tasks with hidden checks and reference
  solutions) and `scripts/run-evals.py` (pass rate, time, tokens, baseline
  comparison); see `evals/README.md`. Next: more tasks mined from failed
  sessions in `.ene/sessions/` (LeanGate's type-check results and
  `RepoSignals` failures can be graders).
- Explicit hook points in the engine's turn for the four lifecycle stages.
  **Done 2026-11-24:** `ene_engine::harness`: `init_context`, `hint`,
  `check_action`, `recover` executables in `ENE_HARNESS_DIR` (JSON in, JSON
  out; a failing hook is skipped), `scripts/run-evals.py --harness DIR`,
  an example in `evals/harness/example/`; see `docs/harness-hooks.md`.
- A sandboxed runner so patched harnesses cannot touch the real workspace.
  **Done 2026-11-24:** `scripts/run-evals.py --sandbox` (on by default with
  `--harness`) runs ene and its hooks under bubblewrap: everything
  read-only, `~/.ene` a throwaway overlay, private `/tmp`, only the task's
  scratch dir writable, network shared.
- The loop. **Done 2026-11-24:** `scripts/optimize-harness.py` (baseline,
  then rounds of: failed runs → engineer ene turn writes a candidate →
  overfit and smoke checks → sandboxed suite run → keep if more passes and
  no fewer holdout passes); see `evals/README.md`. Suite grown to 12
  tasks, six of them modelled on failures `scripts/mine-sessions.py`
  found in real sessions. Next: keep mining as sessions accumulate, and
  run the optimizer with `--repeat 2` or more.

## REA + Decepticon integration (started 2026-12-20)

Port ranked patterns from two read-only source repos into ene, plus
wire their skills/MCP into `~/.ene` (config only; the repo gets code changes
only). Sources (never modified): REA `/home/chakrak/ws/gits/rea` (commit
`ee526bd8d9`, npm `rea-agents@7.1.0`, MIT); Decepticon
`/home/chakrak/ws/gits/Decepticon` (commit `06c5d4e7`, Apache-2.0). Full
brief in the chat prompt of 2026-12-20. One phase per commit (local only);
run `scripts/fmt.sh`, `cargo test` in `rust/` and the nearest `AGENTS.md`
checks after each; report before moving on. Scratch in `~/ws/tmp/rea-wiring/`.

**Phase 0 — wiring (no repo code), partly done:**
- [x] 0.1 `rea` stdio MCP server added to `~/.ene/settings.json` (abs npx
  path; must be updated on nvm node bumps — ene spawns via
  `Command::new(&transport.command)` with no PATH shim,
  `runtime/src/mcp_stdio.rs:1289`). `scrolls` untouched; idempotent; mode 600.
  Decepticon MCP intentionally NOT added (not installed; ask before running
  their installer — entry would be
  `"decepticon": {"command": "<abs>", "args": ["mcp", "serve"]}`).
- [x] 0.2 REA skill `reverse-engineer-anything/` copied to `~/.ene/skills/`.
- [x] 0.3 Decepticon operator skill `decepticon/` copied to `~/.ene/skills/`.
- [ ] 0.4 Curate the 276-skill Decepticon corpus (standalone methodology only,
  drop runtime-bound ones; ~80 cap; add `license: Apache-2.0`; write
  `~/.ene/skills-manifest.md`). Surveyed into `~/ws/tmp/rea-wiring/survey.json`
  (148 hit a binding marker; all 276 lack a license field). **Blocked on a
  decision:** binding filter (keep-if-standalone vs strict) and category focus.
- [ ] 0.5 Verify: `npx -y rea-agents@7.1.0 --version`; `/mcp` shows `rea`
  connected + one engine-free REA tool call on a small file; `/skills` lists
  the corpus + invoke one; re-run all for idempotence.

**Phases 1–8 — code ports (not started):**
- [ ] 1. Retained tool output with paging (highest value). Per-result byte
  budget; over budget → write full output to `~/.ene/cache/…`, return
  head/tail summary + path + offsets; page via the existing Read tool. Keep
  truncation vs retention distinguishable. Model on REA `delivery.next` /
  retained summaries (`rea/docs/reverse-engineering-tools.md`, `rea/src/server`,
  `rea/src/application`). Tests + manual REPL run.
- [ ] 2. MCP client/server deadline split: idle-read/first-byte timeout per
  server (additive to `mcpServers`), so a long Ghidra analysis isn't killed;
  surface "server still working/deadline" naming the server. Mirror
  `api/src/http_client.rs`. Mock slow MCP server + tests.
- [ ] 3. Classify MCP/plugin failures with remediation (boundary kind +
  remedy), feeding ROADMAP pain point 6 and doctor/boot-preflight. Map onto
  `mcpServerStates`/`/mcp`. Taxonomy from REA `error-contract.schema.json` /
  `user-visible-errors.csv`.
- [ ] 4. Prompt-injection shield for untrusted tool output: wrap non-user tool
  results in `<untrusted_tool_output>` + one standing policy line; extend
  `runtime/src/threats.rs` (do not fork); port Decepticon pattern corpus + 34
  regression cases as fixtures; third-party notices for Apache-2.0.
- [ ] 5. **DESIGN FIRST (needs approval before code):** engagement scope/RoE
  as a session object consulted by the permission policy; violation = block +
  report.
- [ ] 6. Destructive-effect annotations on results (outlive-the-call side
  effects), fed into checkpoint/`/undo`. Annotate, do not gate.
- [ ] 7. Evidence provenance chain (source digests, tool, timestamp) for
  security conclusions, built on Phase 1 retained records; no new storage.
- [ ] 8. Benchmark scenarios into `evals/` (adapt Decepticon `benchmark/`
  SCENARIOS/task configs, not the harness; check each benchmark's license
  before vendoring). Goal: repeatable local-Qwen-driving-ene security eval.

Out of scope: REA parsers/provider adapters, Decepticon LangGraph/SDK/Docker
stack, `quantum-agent-*` crates, model-catalog data, adding ene to REA's
`SupportedClients`, vendoring skills into the repo.

## Turn speed and token estimates: open risks (added 2026-12-24)

What could still go wrong after `dd5119a` (faster turns), `f54ca3a` (image
token count) and `aa13c1f` (failed requests in the apps). All of it was
tested against local test servers only at first; on 2026-12-25 also with
DeepSeek V4 Flash and the local Qwen4-35B (see the last section).

- [ ] **Reused connections, the riskiest change.** If a kept connection dies
  silently (the laptop slept, a router dropped it), a request could hang for
  up to about 30 s before ene retries. The limit is set
  (`tcp_user_timeout` in `api/src/http_client.rs`) but untested. Before,
  every turn opened its own connection, so this could not happen between
  turns. Check: message a cloud model right after the laptop wakes up. If
  it hangs, shorten the limit or go back to a client per turn
  (`shared_http_client` → `build_http_client_or_default`); the other fixes
  do not depend on it.
- [x] Try it with a real provider and with the local model. Done 2026-12-25:
  image chats through the web app's back end, a 10 MB image included.
- [ ] Try it with Claude (one large screenshot), and in a real browser (error
  in the chat, "The request failed" notification).
- More code to maintain: the `ene-http` background thread (`send` in
  `api/src/http_client.rs`) and the rule for when a turn can end at once
  (`alone`/`settled` in `ene-engine/src/engine.rs`). If a late sub-agent
  report or queued message is ever lost, look at that rule first.
- The shared estimates (`runtime::tokens`) are not noticeable in use; they
  are there so that a mismatch like the image one is less likely to return.

## Typed events for the web app and editors (idea, 2026-12-24)

- [ ] Replace the hand-built JSON events between `ene-desktop`, `ene-web` and
  the ACP editors with one shared enum. Small benefit, not a separate
  protocol crate for the whole program.

## Live test of 2026-12-25: what is still open

ene `6641cb3` was tested with DeepSeek V4 Flash and the local Qwen4-35B:
the `evals/` suite, terminal, web back end, ACP, resume, `kill -9`, undo,
background jobs and images. What broke is fixed (`8ababa8`; see the
changelog). 14 of the 15 eval tasks passed.

- [ ] `stale-background-job` passed 2 of 3 runs, and failed in an earlier
  one: the model sometimes reports the lost build and asks, instead of
  starting it again. ene's message already says to start it again.
- [ ] Not tested live: `visionModel` describing images for a text-only main
  model (unit tests only).
- [ ] HawkScan has not run: `HAWK_API_KEY` is not set.
- [ ] Auto memory and checkpoints are lost to a renamed project (sessions
  are not).
- [ ] Checkpoint repositories of deleted projects are never removed.
- [ ] The web app ignores the `usage` event.
- [ ] ACP reports `end_turn` for a turn that failed.
- [ ] "Always" for PowerShell and Monitor covers the whole tool.

By design: in `workspace-write` with nobody to approve, sub-agents are
refused. A large image takes the local model about 2.5 minutes.
