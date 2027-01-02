# TODO

## Left from improvement plan 00 (2027-01-02)

Built and tested against mock providers and stand-ins only. Evidence:
`ImprovementPlan/Completed/00/IMPLEMENTATION_PROGRESS.md`.

Not tested:

- [ ] Live providers: OpenCode Go, ChatGPT Plus and the local Qwen, one short
  session each, and a switch from one to the next. Spends Go limits: ask first.
- [ ] Live quality against the baseline (`scripts/run-evals.py`, before and
  after the plan): task success, tokens, time. Spends Go limits: ask first.
- [ ] The OpenCode balance question and `/inspect` on a real screen.
- [ ] `EmbeddedDevice` on a real STM32F407 with OpenOCD and an ST-Link:
  `identify` with the right and a wrong target, `read` against GDB, then
  `flash` and `reset` (steps in the progress file, H01).
- [ ] `Embedded` on a real PlatformIO or ARM GCC project (neither toolchain
  is installed here).
- [ ] Language-server rename and hierarchy where CI has no server: those
  tests skip there.
- [ ] HawkScan: needs `HAWK_API_KEY`.
- [ ] Context saved by reading one symbol instead of a whole file (S01).

Not built:

- [ ] `embeddedDevices` does not cover `openocd`, `st-flash` or GDB typed as
  shell commands; only a deny rule does.
- [ ] No serial or GDB/MI adapter of its own; the model uses `Pty`.
- [ ] `MergeWorktree` merges agents of the running session only, and refuses
  overlapping edits instead of merging them line by line.
- [ ] No token limit for a single sub-agent.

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

## Harnyx-style harness optimization (built, no proven harness yet)

Added 2026-10-19. An optimization loop around ene's harness rather than the
model: an "engineer" model patches the five lifecycle hooks, the patch runs in
a sandbox on the same tasks, and it is kept only if more of them pass. See
`evals/README.md` and `docs/harness-hooks.md`.

Built:

- [x] Task suite with automatic checks (2026-11-24): `scripts/run-evals.py`,
  24 tasks in `evals/tasks` (injection and compaction 2026-12-29, two mined
  from real sessions 2026-12-29) and 17 from real projects in
  `evals/repo-tasks`.
- [x] Hooks `init_context`, `hint`, `check_action`, `recover` (`pre_stop` and
  skills since 2026-12-31) in
  `ENE_HARNESS_DIR` or `harnessDir` (2026-11-24).
- [x] Sandbox for untrusted harnesses (2026-11-24).
- [x] The loop, `scripts/optimize-harness.py` (2026-11-24); since 2026-12-29
  with earlier candidates and full runs for the engineer, a final task set,
  and the searches `--method autosaddler` and `--method harnessflow`. Both
  were tried on opencode/hy4-flash with four tiny made-up tasks, one run
  each: that shows they work, not that they help in real use.
- [x] Ideas from three more papers (2026-12-31): `--method activesaddler`
  (ActiveSaddler, arXiv 2610.00906), a gate that lets neither side of the
  holdout split lose and `--candidates` (Self-Harness, arXiv 2606.09498),
  `--self-consistency` (RHO, arXiv 2606.05922). Only hooks and skills can change,
  not the agent's code as in the papers. Tested with a fake model and a
  simulation only: no gain is proven yet.

- [x] And from three more (2026-12-31): `--strict`, `--max-task-tokens`,
  `--max-diff-bytes` (RSIBench; arXiv 2611.22299) and `--method haste` against
  attacks (HASTE, arXiv 2610.02920). Tested in the same way.

Open, in this order:

- [ ] Harder tasks: a good model passes nearly all of `evals/tasks`, so there
  is little to learn from. Best source: turns that went wrong in real
  sessions. `scripts/mine-sessions.py` ranks them; making a task of one is
  manual, without private content.
- [ ] A real optimization run on those tasks with `--repeat 3`. Takes hours
  and much of a provider limit: ask first. An engineer session takes about
  10 minutes on hy4-flash, so keep `--engineer-timeout` at 900 or more.
- [ ] Compare the methods on the same tasks and number of task runs, first
  `autosaddler` with `activesaddler` (same `--budget`, `--seed` and batch size,
  `--rounds` high enough that the budget ends the search).
- [ ] More fixed attack cases (tasks with a `canary`): `haste` chooses by three.
- [ ] The rest of RHO: pick hard and varied past sessions (DPP), replay them and
  rank pairs of runs without checks. Needs their old workspaces restored first.
- [ ] Try the winning harness in daily use (`harnessDir`).
- [ ] AutoSaddler's evolution session has combined several candidates only in
  tests with a fake model; watch it in the real run.

## RL-trained compaction (CompactionRL, added 2026-12-29)

arXiv 2607.05378. PPO training in which a model learns to write its own
compaction summaries: the summary tokens share the reward of the task, with a
critic, token-level loss normalization and an advantage estimate corrected
across the compaction boundaries. Gains of 5 to 7 points on SWE-bench Verified
and Terminal-Bench 2.0.

Not a switch in ene: it changes the model's weights. The paper trains 30B and
106B models with a critic of the same size (64 H800 GPUs, about 1,500
GPU-hours); this computer has a 4 GB GPU, and the paper links no trained
weights. How its rollouts compact (a model-written
summary with the last turns kept verbatim) is what ene does already. A
`/rlcompaction` that only changed the prompt would promise what it is not.

- [ ] A model just for the summaries: a setting (say `compactionModel`) and
  a command. Needs no training. In the paper, changing only the summarizer
  moved SWE-bench Verified from 49.0 to 55.5.
- [ ] Measure it with `evals/tasks/compacted-decisions` and
  `long-handover-chain`, and more tasks that compact several times.
- [ ] Export eval runs as training data: the segments between compactions,
  each summary, and whether the check passed.
- [ ] Training itself, on rented GPUs (the paper used slime,
  github.com/THUDM/slime). Then `rlCompaction` in the settings and
  `/rlcompaction on|off` choose the trained model for compaction. Best results
  need it to do the task too, not only the summary.

## Turn speed and token estimates: open risks (added 2026-12-24)

What could still go wrong after `dd5119a` (faster turns), `f54ca3a` (image
token count) and `aa13c1f` (failed requests in the apps). All of it was
tested against local test servers only at first; on 2026-12-25 also with
DeepSeek V4 Flash and the local Qwen4-35B (see the last section).

- [x] Reused connections. Tested 2026-12-25 with a kept connection whose
  packets were dropped: a request hung for 31 s, then went through on a new
  one. The pool's idle limit does not count time asleep, so this could
  happen after any wake-up; ene now notices the sleep and connects anew (31.8 s →
  0.0 s with a simulated sleep). Still about 30 s: a connection a router
  forgot within its minute in the pool, or a sleep in the middle of a turn.
- [ ] Message a cloud model right after a real sleep of the laptop.
- [x] Try it with a real provider and with the local model (2026-12-25).
- [x] Claude with one large screenshot (19 MB, 3840×2160), and the web app in
  Chrome: error in the chat, "The request failed" notification (2026-12-25).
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

- [ ] HawkScan has not run: `HAWK_API_KEY` is not set and `hawk` is not
  installed.
- [ ] "Always" for `Pty` and `REPL` still covers the whole tool, as it did for
  PowerShell and Monitor.

By design: in `workspace-write` with nobody to approve, sub-agents are
refused. A large image takes the local model about 2.5 minutes.

## Left from improvement plan 01 (2027-01-02)

Modes (`/mode`, `execution`) and the observed network are built and tested with
scripted replies only. Details: `ImprovementPlan/Completed/01/HybridAdaptiveToolCallArch/IMPLEMENTATION_PROGRESS.md`.

Not tested:

- [ ] `/mode` with a real model: does it write task lists with `id`, `after` and
  `paths`, and does `auto` open helpers at sensible moments?
- [ ] The comparison the plan asks for before any default changes: alone, one helper
  and several on the same real tasks (D2), and auto against alone (D3). Costs real
  requests, so ask first.
- [ ] The limits (200,000 tokens, 16 calls, 180 s) on real helpers; they are estimates.
- [ ] `/mode` on a real screen and in the web app.
- [ ] HawkScan (no `HAWK_API_KEY`).

Not built:

- [ ] What is left of an OpenCode Go or ChatGPT plan as `remaining_quota`; it is
  unknown to the rules unless `--max-budget-usd` is set.
- [ ] Stopping a reply already on its way at the token limit: it can go past it.
  A provider that reports no usage is not limited by tokens at all.
- [ ] A revision number on messages to a helper, to tell a report written before the
  message from one written after it.
- [ ] Records of how each decision turned out, needed before a network is trained on
  more than the rules. The present one imitates them and stays unused.
