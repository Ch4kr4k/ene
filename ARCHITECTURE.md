# Ene Architecture

How the `ene` binary is put together: which crate owns what, how one request
flows from the prompt to the model and through tools, and where state lives.
For day-to-day use, see [`MANUAL.md`](./MANUAL.md). For build and command
references, see [`USAGE.md`](./USAGE.md) and [`rust/README.md`](./rust/README.md).

Line numbers below are approximate landmarks; the big files move often.

## Repository layout

```text
ene/
├── rust/                 # canonical Cargo workspace (16 crates) → `ene` binary
├── tests/                # Python unittest suite for scripts/ (not the runtime)
├── editors/vscode/       # VS Code / RSCode extension: the web app in a panel
├── docs/                 # topic guides and g0XX gate verification maps
├── scripts/              # fmt.sh, install-local.sh, dogfood-build.sh, roadmap helpers
├── ARCHITECTURE.md       # this file
├── MANUAL.md             # user manual for the interactive CLI
└── USAGE.md              # task-oriented command reference
```

## Crates

```text
                     rusty-claude-cli  (bin: ene, argument parsing)
                            │
                         ene-tui  (REPL, rendering, input, subcommands)
                            │  also: ene-session (one chat, no terminal), ene-engine (turns)
          ┌──────────┬──────┴──────┬───────────┬─────────┐
          ▼          ▼             ▼           ▼         ▼
        tools ──► commands      plugins       api     runtime
          │  │        │                        │        ▲  ▲
          │  └────────┼────► documents         └────────┘  │
          └───────────┴────────────────────────────────────┘
                 runtime ──► plugins, telemetry
```

| Crate | Kind | Owns |
|---|---|---|
| `rusty-claude-cli` | bin `ene` | Thin `main` that calls `ene_tui::cli_main()`; holds the black-box tests |
| `ene-tui` | lib | Argument parsing, REPL, line editor, streaming renderer, permission prompts, slash-command handlers, doctor/status/JSON surfaces |
| `ene-session` | lib | One chat without a terminal, shared by the REPL, the web app and editors: `Chat` (`chat.rs`: session, runtime, settings), its turns (`turns.rs`), tool execution and what the model gets back, MCP state, hooks, fallbacks, system prompt. It reaches the user only through the `FrontEnd` trait (`front_end.rs`), implemented by `terminal.rs` and `desktop_agent.rs` in `ene-tui` |
| `runtime` | lib | `ConversationRuntime` (a session with its client, tool executor, usage and compaction), the turn guards (`turn_guards`, `text_tool_calls`), sessions, config, permissions policy, prompt assembly, hooks, MCP, compaction, snapshots, background jobs, turn-time keyboard watcher |
| `api` | lib | Provider clients (Anthropic Messages, OpenAI-compatible: OpenAI, xAI, DashScope, Ollama, local servers), SSE parsing, HTTP client/timeouts/proxies, `ApiError` |
| `tools` | lib | The tool registry: 60 tool specs with JSON schemas and their implementations (`execute_tool`) |
| `commands` | lib | Slash-command specs (57), parsing, help rendering |
| `documents` | lib | Read Office/PDF/notebook files as text; write `.docx`/`.pptx`, edit `.xlsx` |
| `plugins` | lib | Plugin manifests (`.claude-plugin/plugin.json`), install/enable/disable, plugin tools and hooks |
| `telemetry` | lib | Request identity and analytics sinks |
| `mock-anthropic-service` | lib+bin | Scripted `/v1/messages` mock used by CLI integration tests and the parity harness |
| `ene-analog` | lib+bin | A lean alternate agent loop over `api` + `runtime` |
| `ene-engine` | lib | ene on the Infinity runtime (`infinity-agent-core`): `EneModelProvider` (ene's providers as an Infinity `ModelProvider`), `EneTool` (registry tools with policy checks; fast tools inline, slow ones dispatched so the thread yields), the `parallel_tools` batch, the turn guards (`guards`, `reply`), and `Engine` (a local agent system on a `LocalSet`, child threads included). Every turn runs here; see [`docs/infinity-engine.md`](docs/infinity-engine.md) |
| `ene-rag-service` | bin | Standalone axum RAG service (SQLite, optional Qdrant) |

Dependency rules that matter:

- `tools` depends on `commands`, never the reverse.
- `runtime` has no HTTP client; the provider network code lives in `api`.
- `unsafe_code` is `forbid` across the workspace.

## The CLI binary

`rust/crates/ene-tui/src/`:

| File | Role |
|---|---|
| `lib.rs` (~3.5k lines) | `cli_main()` is only the error envelope; `run()` dispatches the `CliAction` enum (`action.rs`) that the binary's `parse_args` (`rusty-claude-cli/src/cli_args.rs`) builds with the helpers listed in `args.rs`. Each area has a module (`doctor.rs`, `status.rs`, `tool_display.rs`, …; see the crate's AGENTS.md), re-exported from `lib.rs`. `run_repl` (`repl.rs`) and `LiveCli` (`live_cli.rs`) drive the interactive session; `LiveCli` wraps an `ene_session::Chat`, and its methods are split into `live_turn.rs` (turns), `live_session.rs` (session/model/permission state) and `live_reports.rs` (read-only reports). In `ene-session`, `AnthropicRuntimeClient` (`provider_client.rs`) adapts `api` to the runtime's `ApiClient` trait; `CliToolExecutor` (`tool_executor.rs`) adapts `tools`; `CliPermissionPrompter` (`permission_prompt.rs`) asks the user. Unit tests are in `tests.rs`. |
| `input.rs` | Raw-mode line editor (crossterm): markdown highlighting, multi-line input, paste placeholders, `/` command menu, tab completion, persistent history, Ctrl+C handling |
| `render.rs` | Streaming markdown renderer (word-by-word text, syntax-highlighted code via syntect, buffered tables), tool-call lines, diffs, the "thinking" animation, themes |
| `repl_commands.rs` | REPL-only commands: checkpoints (`/undo`, `/rewind`), `/plan`, `/effort`, `/usage`, `/context`, `/tasks`, `/files`, `/copy`, `/paste`, `/image`, `/theme`, `/retry`, `/add-dir`, `/rename`, prompt-backed review commands |
| `init.rs`, `setup_wizard.rs` | `ene init` scaffolding and the first-run provider setup |

## The asynchronous engine

Every turn runs on `ene-engine` (the previous synchronous loop,
`ConversationRuntime::run_turn`, was removed). Every input is a message to a thread. A thread's
slice runs one completion and persists the turn, then dispatches its tool
call and yields; the result comes back as a new message. Threads are FIFO
inside themselves and concurrent with each other, and the model creates
them with `spawn_thread`.

```text
REPL / ene -p ──► LiveCli::run_turn_inner ──► live_engine ──► Engine::run_turn_blocking
              (multi-thread tokio runtime + LocalSet)
                 LaunchingSystem ── root thread ── child threads …
                   │ ModelProvider = EnePrompt(EneModelProvider)
                   │   strip Infinity's base prompt, pack a reply's calls
                   │   into `parallel_tools`, unpack them for the provider;
                   │   check each reply (reply.rs) and tell TurnGuards
                   │ Tool = EneTool (hooks → policy → TurnGuards → tool)
                   │   inline: execute_synchronous (spawn_blocking)
                   │   slow:   execute → spawn_blocking → result message
                   ▼
                 EngineEvent stream → stdout/stderr printer
```

The run ends when every thread is idle. `-p`, `--compact`, `/btw` and
internal prompts use the same engine (`run_engine_turn_quiet`,
`run_engine_side_prompt`). `Agent` sub-agents stay owned by `tools`, which
runs each sub-agent turn through the `tools::SubagentRunner` the CLI
installs at startup (`ene_engine::subagent::runner`): a separate engine per
turn on the agent's id, with only that agent's tools and a cap of 32 model
calls. The design and the phase plan are in
[`docs/infinity-engine.md`](docs/infinity-engine.md).

A process-wide limiter (`runtime::agent_limiter`) caps how many sub-agents run
at once — workflow, background, foreground and `ExecuteCode` agents share one
counting semaphore sized by `agents.maxParallel` (default 6, 1–64; a project
file may only lower it). Each agent takes an RAII `Permit` before it runs, so a
success, error, abort or panic frees the slot; extra agents queue. A parent
that blocks waiting on its own child calls `agent_limiter::relax`, which gives
the parent's permit back for the wait so the child can get a slot (no deadlock
at `maxParallel = 1`). `build_runtime_config` keeps the limiter in step with
the loaded setting.

`runtime::execution` holds the mode (`/mode`, `execution`), what the current
task did and the helpers it has. It sits beside the loop and never drives it:
`TurnGuards` tells it of calls and replies and asks it whether a helper's call
may run, the provider wrapper tells it the tokens, `execute_agent_with_spawn`
asks `admit` before any sub-agent starts (also those of workflows and
background skills), and `agent_limiter::hold_to` lowers the slots. Without a
mode, every one of these answers "yes". After each reply of the root thread
it judges the task: `runtime::strategy::rules` (pure, the contract
`ene.strategy.v1`) score sixteen numbers, the limits and the task list bound
the result, and `Hysteresis` follows it in `auto`. The network in
`runtime/src/strategy/weights-v1.json` (compiled in, never read from a
project) runs on the same numbers; its answer only goes to the `decision`
event and `/mode`.

## Lifecycle of one REPL request

```text
LineEditor::read_line ──► LiveCli::run_turn
                             │ begin_checkpoint      (shadow-git "before" snapshot)
                             ▼
                   LiveCli::run_engine_turn  (ene-tui/src/live_engine.rs)
                     engine_config: provider (session client, reply budget,
                       thinking budget, fallbacks), registry with MCP tools,
                       PermissionPolicy, hooks, CliPermissionPrompter,
                       CliToolExecutor, GuardConfig
                     TurnKeyWatcher::start (Esc / Ctrl+C / type-ahead)
                     Engine::run_turn_blocking(session messages, prompt)
                       root thread: completion → tool calls → results → …
                       queued prompts go straight to the root thread
                       guard follow-ups (continue, verify) after a reply
                     push the turn's messages onto the session
                     record usage, auto-compact if the context is full
                             ▼
                   LeanGate rounds → finish_checkpoint → persist session
```

Key points:

- **A fresh engine per turn.** Each turn builds its engine from the current
  session and settings (model, effort, permission mode), so per-turn
  settings never leak. The root thread's id is the session id, which keeps
  the system prompt, and a local server's prompt cache, the same. Building
  it takes about 10 ms; what is slow to set up outlives it: MCP servers and
  the tool registry belong to the session, and connections to a cloud
  provider to the process (`api/src/http_client.rs`: `shared_http_client`,
  and `send`, which runs them on a runtime of their own). A run ends with
  its reply; only one that used threads, timers or follow-ups first waits
  `IDLE_GRACE` for a message that may still come.
- **Parallel tool calls.** The calls of one reply go to the internal
  `parallel_tools` tool (`ene_engine::batch`): each run of consecutive
  read-only calls (`read_file`, `grep_search`, `WebFetch`, …) runs on scoped
  threads; any other call runs alone. Order is preserved, so a write never
  overtakes a read.
- **Full-screen view.** The REPL draws the whole window (`turn_keys::screen`,
  entered from `run_repl`, `ENE_FULLSCREEN=0` to skip). For the session,
  stdout and stderr go into a pipe; a relay thread feeds the bytes into a
  small terminal emulator (`turn_keys::vt`): the conversation is kept as
  unwrapped lines of styled cells (wrapped when drawn, so resizes reflow) and
  the bottom pane as a grid that wraps like a terminal. Code that draws the
  input box or a prompt writes its usual cursor-relative frames through
  `screen::write_pane`, which marks them for the pane; `commit_pane` moves a
  submitted prompt into the conversation. A draw thread paints changed rows
  of the alternate screen; mouse wheel / PgUp / PgDn / Ctrl+Home/End scroll
  the conversation (anchored while scrolled up). Mode and query sequences
  (bracketed paste, kitty keyboard, OSC 52) are passed to the terminal. On
  exit the conversation is printed to the normal screen; a panic hook puts
  the terminal back. Collapsible output (a long tool call or result, a
  thinking block) is printed between `screen::fold_begin`/`fold_full`/
  `fold_end` marks: the short form goes into the conversation, the
  untruncated one (rendered with the CLI's display limits off) is kept
  aside, and a click on it or Ctrl+O splices one for the other. The
  background-task view (`screen::open_tasks_view`, opened by clicking the
  footer's "N shells" or a job's start line, or `/tasks view`) draws a job's
  output tail (`BackgroundJobs::peek`, which leaves the model's read offset
  alone) in place of the conversation, redrawn while it is open.
  Cells also carry a link and a no-wrap block: links (OSC 8) are found under
  the pointer, and a block printed with autowrap off (`?7l`, code and tables)
  is cut at the edge and scrolled sideways. A click on a link, a file name or
  an image goes to the CLI (`open_target.rs`), which opens a browser, the
  file panel (over the diff panel) or the viewer. A group of tool calls
  (`tool_groups.rs`) is a live fold (`fold_begin_live`): `fold_drop_live`
  takes the line back so that its next form replaces it.
- **Images in sessions.** An image sent with a prompt stays on its message
  (`engine::attach_images`), so later turns see it. On disk the message names
  a file in `<session>.jsonl.images/` (by content hash; only such names are
  read back); without the file it loads as a text note. A resumed session is
  drawn again by the live view's own code (`live_engine::show_conversation`).
- **Images from tools.** Tool results are text; a tool names a picture with
  an output line `ene-image: /path.png` (`runtime::tool_images`), and the
  engine attaches it to the tool result as an image part, sending only the
  newest two (`reply::prepare_history`). The OpenAI-compatible request moves
  such image messages after the whole run of tool results, so parallel tool
  calls stay paired. The `Browser` tool uses this for
  screenshots. Every image, from a tool or a user, goes through
  `tool_images::for_model`: a large one is made smaller, a BMP becomes a PNG
  and a damaged one is named in the text instead, because a provider refuses
  the whole conversation for one bad image. If one refuses an image all the
  same, that request is sent again with it as text. A model that takes no
  images (the models.dev catalog's `modalities.input`, or a provider that
  refused one: OpenRouter's "No endpoints found that support image input",
  llama-server without `mmproj`) gets each image as text: `visionModel`'s
  description or a note (`provider_recovery::images_as_text`, called by
  the engine provider's `with_image_text`).
- **Inline images.** `ene-tui/src/term_image.rs` draws `![alt](url)`
  in kitty/Ghostty with Unicode placeholders: the PNG (decoded and scaled
  with `image`, SVG rasterised with `resvg`) is sent once as a quiet virtual
  placement (`ESC _ G a=T,U=1`), then each row is U+10EEEE coloured with the
  image id plus a row diacritic. Being text, the placeholders survive the
  full-screen emulator, which keeps one combining mark per cell and passes
  `ESC _ G` through. The alternate screen holds its own images, so the
  graphics commands are replayed before the conversation is printed on exit.
- **Mermaid.** ```` ```mermaid ```` blocks are rendered in-process:
  `mermaid-rs-renderer` lays the diagram out to SVG. The CLI
  (`ene-tui/src/mermaid.rs`, called from `render.rs` when a fence
  closes, streamed or not) sends that SVG through `term_image::show_bytes`,
  or uses `mermaid-text` for box-drawing text when the terminal has no
  graphics. ene-web (`render.rs`) embeds the SVG as an `<img>` (dark and light
  variants).
- **Diffs and the diff panel.** Write and edit tools report unified-diff
  hunks with 3 context lines (`runtime::line_diff`, Myers' algorithm after
  trimming the common start and end; past 4,000 differing lines the middle is
  reported replaced). `diff_view` (CLI) draws hunks Claude Code style:
  numbered rows, `+`/`-` rows on full-width green/red, syntect colours, long
  lines wrapped with the marker. The screen can show a side panel
  (`screen::set_side_panel`, a `PanelRender` closure called with the panel's
  width, outside the screen lock): at ≥110 columns it takes two fifths of the
  window with its own scroll (the wheel goes to whatever is under the
  pointer) and a ✕; narrower, a dismissible notice box sits above the pane.
  `diff_panel` fills it with `git diff HEAD` plus untracked files, worked out
  on a background thread (pre-drawn there for the current width) after edits,
  turns and `/diffpanel`. Output is wrapped to `screen::conversation_cols`;
  a line drawn wider before the panel opened is cut, not wrapped, where its
  overflow is only padding or a rule.
- **Scheduling and monitors.** `runtime::scheduler` holds the session's
  cron tasks (CronCreate; 5-field expressions in local time, via `chrono`)
  and the single pending wake-up of a self-paced `/loop` (ScheduleWakeup).
  The line editor polls it while idle, next to background-job notices; due
  prompts come back as `ReadOutcome::Wake` and run as turns, so a scheduled
  prompt never interrupts a running one. Cron tasks are kept in
  `~/.ene/scheduled/`, one file per session, locked while that session lives;
  a new session in the same folder takes over unlocked ones. A Monitor is a background job
  (`BackgroundJobs::start_monitor`) whose new lines a watcher thread turns
  into notices every 250 ms, with a timeout and a lines-per-minute cap.
- **Local tools.** `tools::local_tools` implements Claude Code tools without a
  hosted service: worktrees (`git worktree`, cwd switch), sub-agent messaging
  (finished agents keep their `Session`; SendMessage resumes them on a thread,
  replies arrive as notices; `runtime::live_sessions` reaches other running
  ene sessions through a locked file and an inbox folder each in
  `~/.ene/live/`), notifications, findings, feedback drafts, user
  files, EndConversation (a flag the REPL checks before each prompt) and
  WaitForMcpServers (status the CLI records after MCP discovery). The CLI
  supplies background-session rows and MCP status through setter hooks.
- **LSP.** `tools::lsp_tool` starts a language server per (command, project
  root) on first use, speaks JSON-RPC over stdio, opens and re-syncs files
  before each request, answers the server's `workspace/configuration`
  requests, and keeps `publishDiagnostics` per file. Requests time out after
  60 s; positions are 1-based at the tool boundary.
- **Activity row.** While a turn runs, a block shows an animated activity
  row, the input box and the status line: the pane in full-screen view, or
  (`turn_keys::live`, inline view) a block drawn right under the output by a
  turn-long relay that erases it, writes the output and draws it again.
  Prompts that read the keyboard mid-turn hold `turn_keys::pause()`, which
  hands the pane (or the space under the output) to them. Code that asks
  whether stdout is a terminal uses `turn_keys::stdout_is_terminal()`. `ene-tui`'s `turn_keys` keeps the activity state (`begin_model_request`,
  `note_text`, `note_reasoning`, `begin_tool`/`end_tool`, called from the
  stream loop and the tool executor) and redraws it every 0.1 s from the
  key-watcher thread. Labels: Thinking, Writing, Working (silent mid-reply;
  a note after 20 s, since Ollama sends tool calls only when complete),
  Preparing/Running <tool>.
- **Margins.** Replies, tool output and the permission box go through
  `render::MarginWriter`, which word-wraps inside a two-column margin on both
  sides, measures visible width (ANSI- and Unicode-aware), and repeats the
  indent, bullet indent or `|`/`!` gutter on wrapped lines. Off a terminal it
  passes bytes through unchanged.
- **Type-ahead.** While a turn runs, `ene-tui`'s `turn_keys` puts the terminal in
  no-echo mode and reads keys: a line finished with Enter is queued and
  delivered to the model before its next step; unfinished text is pre-filled
  at the next prompt. A status line at the bottom shows what is being typed.
- **Tool output cap.** `ENE_TOOL_RESULT_MAX_CHARS` truncates what a single
  tool call sends back to the model (unset: no cap), to protect small context
  windows. `read_file` results go to the model as plain text with a
  `[path: lines a-b of n]` header and are cut at a line boundary, ending with
  the `offset` to continue from. When the cap is set, a `read_file` page is
  sized to the model's context window instead (about a quarter of it, 4k-100k
  characters; `read_file_budget`), so large-context models read whole files;
  up to 64k windows a page is half that, as the prompt, tools and reply
  already take half the window. Lines are numbered (`<n>\t<text>`, as
  Claude Code, opencode and hermes number them). A read of a whole file
  (no `offset`/`limit`) that does not fit in one page returns the file's
  outline instead: the numbered lines that start its functions, types and
  sections (`read_file_outline_for_model`); the same call again returns the
  first page. Paging through whole files filled a 32k window, compaction
  dropped them, and the model read them again (nine compactions in one run).
  The terminal shows the range the model got, not the range the tool read.
  A `read_file` result identical to one still in the session (unpruned) is
  replaced by a short "unchanged, see above" note
  (`ConversationRuntime::note_unchanged_read`, after hermes' read dedup).
- **The same system prompt in every session.** The engine's thread line goes
  into the first user message (`move_session_context` in
  `ene-engine/src/provider.rs`), and for `local/` models everything after
  `SYSTEM_PROMPT_DYNAMIC_BOUNDARY` too (folder, git state, project
  instructions). A server reuses a prompt it has read only as far as it is
  the same; Qwen4 can only be resumed where a user message starts, so one
  new line in the system prompt cost a full read (~110 s for 10k tokens).
- **Deferred tools, Claude.** `mark_deferred_tools` sends every tool from the
  first request on, the specialised ones with `defer_loading`, and the client
  writes a `ToolSearch` result as `tool_reference` blocks
  (`api/src/deferred_tools.rs`). `tools` never changes, so signed thinking
  and the prompt cache survive a load. A server that refuses the field, or a
  fallback model on another API, gets the loaded tools in full instead.
- **Deferred tools, other models.** Tools outside `ALWAYS_LOADED_TOOLS`
  are sent only as names in `ToolSearch`'s description
  (`defer_tool_definitions`); a search loads its matches into
  `LOADED_TOOLS`, returns their full definitions, and they are sent from the
  next request on (hosted models used to get all 87 in full; Nemotron then
  told the user it had no tool for the web). `NEVER_SENT_TOOLS` (the
  test-only `TestingPermission`) never reach a model. The system prompt
  names the loaded settings files but no
  longer includes the merged settings.
- **Token estimates.** What a provider has not counted is estimated in
  `runtime::tokens` only: `text` (4 bytes a token), `dense` (3, on the safe
  side, where something must fit) and `IMAGE` (by pixels, never by the
  length of the base64 data). Limits belong to the model and are worked out
  in `ene-session` (`known_context_window`, `reply_budget`,
  `effective_auto_compaction_threshold`).
- **Model-sized limits.** Auto-compaction triggers at the model's window
  minus its reply budget and a margin for every model whose window is known
  (`window_auto_compaction_threshold`), not only local ones. Hosted models
  write the compaction summary themselves (`ApiClient::summarize`,
  `runtime::SUMMARY_SYSTEM_PROMPT`); local ones keep the summary built from the
  messages. Non-`read_file` tool results are capped per model
  (`tool_output_budget`) and saved whole to `~/.ene/tool-output/` when cut.
  Session JSONL keeps blocks up to 256k characters. OpenRouter requests for
  Anthropic and Gemini models carry `cache_control` markers
  (`openai_compat::add_cache_markers`), and so do requests to Anthropic itself
  (`anthropic::add_cache_breakpoints`): the system prompt, which covers the
  tools before it, and the two newest user messages.
- **Side questions during a turn.** `/btw` typed while a turn runs goes to
  `turn_keys::set_side_question_handler`: the CLI answers it on a thread from
  the last request sent to the model (`SIDE_CONTEXT`) and the answer goes to
  the side chat (`turn_keys/side.rs`: its state, keys and box; the full-screen
  pane is a `screen` panel). Never call into the screen with the chat locked. Other slash commands
  go to `turn_keys::set_command_handler` (`run_command_during_turn`): the ones
  that need no `LiveCli`, or only read the session (`session_view.rs`, a copy
  of it with the usage so far), run on the key watcher's thread, the rest stay queued
  for the REPL loop and are never passed to the model. Typed messages reach the
  model after a tool step or, when the step was the final reply, continue the
  turn (`ConversationRuntime::pass_queued_to_running_turn`). ene desktop's
  agent queues prompts that arrive during a turn with
  `turn_keys::queue_for_running_turn`.
- **Reasoning across a turn's steps.** The OpenAI-compatible request sends
  each assistant message's thinking back as `reasoning_content` for the running
  turn (after the last user request) to local models and to models models.dev
  marks `interleaved` (as `reasoning` to OpenRouter, which passes it on), as
  hermes and opencode do. Without it, thinking models
  lost their plan between tool calls and re-derived it at every step. For
  `local/` models each step's reasoning is replayed from its end, at most
  4,000 characters (`replayed_reasoning`, `ENE_REASONING_REPLAY_MAX_CHARS`):
  one 36k-character step otherwise took ~9k tokens of a 32k window on every
  later step. A reply
  cut off while still thinking is continued with the tail of that thinking and
  an instruction to decide and act, not a bare "continue"; the cut-off reply
  itself is not kept, since replaying a whole reply budget of thinking filled
  small windows and forced a compaction that dropped the files just read.
  For `local/` models that next request also switches thinking off
  (`chat_template_kwargs.enable_thinking = false`), since Qwen asked to think
  briefly still thought up to the limit again. The 3-continuation cap counts
  cut-offs in a row; a tool call in between resets it. The request after a
  tool call cut off at the limit also goes without thinking
  (`ApiRequest::follows_thinking_cut_off`). A reply that stops
  with only thinking is handled like one cut off mid-thought (hermes treats
  such replies as empty and retries); it used to end the turn silently.
- **Capabilities prompt.** `capabilities_prompt` (terminal and desktop agent)
  tells the model what it can do beyond code: showing pictures, which tool
  fetches what, `/undo`.
- **Desktop slash commands.** The desktop agent runs the REPL's
  non-interactive slash commands (`DESKTOP_SLASH_COMMANDS`) through
  `handle_repl_command`, capturing what they print (stdout/stderr redirected
  to a pipe with `nix`) and sending it as a `notice`; its turns are
  checkpointed for `/undo`.
- **Image check.** After a turn (REPL and desktop agent), the reply's
  Markdown images are fetched as the app fetches them (`image_check`,
  `image_problem`); ones that fail or are not images go back to the model in
  one follow-up turn, as LeanGate does for type errors.
- **Prompt progress.** Requests to `local/` models ask llama.cpp for
  `return_progress`; its `prompt_progress` chunks reach
  `api::set_prompt_progress_hook`, which the CLI shows on the activity row
  and spinner and the desktop agent sends as `progress` events.
- **Shell.** The bash tool, its sandbox and `Monitor` run commands with
  `bash -c` when bash is installed (`runtime::shell_program`), else `sh -c`;
  where `sh` is dash, models' bash syntax (`<(...)`, `[[ ]]`) failed.
- **Tolerant tool calls.** Calls by other agents' tool names (`Read`, `read`,
  `Bash`) resolve to ene's tools (`CliToolExecutor::resolve_tool_name`), and
  the file tools accept their argument names (`file_path`, `oldString`, …).
  `edit_file` matches exactly, then with typographic quotes/dashes/spaces as
  plain ones, then line by line ignoring trailing whitespace and `\r`, then
  ignoring indentation when that finds a single place (`find_edit_matches`,
  after opencode), re-indenting `new_string` to the file (`reindent`); line
  numbers copied from `read_file` output are stripped.
  It refuses an `old_string` that occurs more than once unless `replace_all`
  is set. A miss shows the closest lines of the file, numbered
  (`closest_lines`, as aider does), so the model fixes `old_string` without
  re-reading the file. Tool errors reach the model as plain text.
- **Repeat guard.** When a tool call repeats the previous call exactly and
  gets the same result, the CLI adds a note to that result telling the model
  that repeating it will not return anything new (`CliToolExecutor::note_repeated_call`).

## Interrupts: Esc and Ctrl+C

One `HookAbortSignal` per turn: `TurnKeyWatcher` (`ene-tui/src/turn_keys.rs`)
sets it when Esc or Ctrl+C is pressed during the turn (the desktop app's Stop
sets it through `desktop_agent`). The engine's control loop sees it, shuts
the agent system down (running completions are interrupted and their
partial turns kept) and returns; `ToolHost` enters
`runtime::TurnAbortScope` around each call, so running shell commands end
too. A slow tool other than a shell command that has already started
finishes in the background.

Outside a turn, `ignore_ctrl_c_in_repl` (installed once by `run_repl`) keeps
SIGINT from killing the process. At the prompt the editor is in raw mode, so
Ctrl+C arrives as a key: it clears the input, and on an empty input it arms a
2-second "Press Ctrl-C again to exit". Queued prompts are moved back into the
input box when a reply is stopped.

## Providers and the network layer

`api::ProviderClient` picks a backend from the model name and environment
(`ANTHROPIC_*`, `OPENAI_*`, `XAI_API_KEY`, `OLLAMA_HOST`, `DASHSCOPE_*`). A model name that says no provider is
refused (`api::check_model_route`); ene does not guess from the keys that
are set.
Both backends stream SSE into a common `StreamEvent` type.

`OpenAiCompatClient::route` decides per request where an `opencode/` model
goes: `opencode_billing::approve` returns the Go subscription's API, or the one
paid from the balance, or refuses (`ApiError::OpenCodeBlocked`). Whether the plan
has the model (`Eligibility`) and whether ene may spend are separate: a failed,
partial or unreadable lookup is `Unknown`, never "so the balance". The lookup is
kept for 15 minutes per server, credential and workspace, asked once by
concurrent requests, and dropped at sign-in and sign-out; approvals have the
same scope and are for one model. They come from `ene-session/src/spending.rs`,
which asks before a turn, or from `opencodeBalance` in the user's settings. An
account request checks again, as its token is added, that the workspace is still
the approved one. `/model` and the cost labels read the same lookup. Models the catalog lists with OpenAI's Responses API go there;
`api/src/providers/responses.rs` translates the chat-completions body and the
reply's events, so request building and stream reading stay shared. Claude models
go through `AnthropicClient` instead (`OpenAiCompatClient::claude_client`), at
OpenCode's copy of the Messages API: its chat completions neither cache nor hand
back signed thinking.

`chatgpt/` models go to OpenAI's public Responses API with the token of a
ChatGPT sign-in (`api/src/providers/chatgpt.rs`), through the same translation.
`chatgpt::fit_body` then makes it what the plan accepts: always streamed, the
system prompt as `instructions`, tools in an `additional_tools` item, no
sampling or output limits; large bodies are zstd-compressed.
`chatgpt::explain` turns its errors into what the user can do.

What each Claude model takes in a request is in `api/src/providers/claude.rs`
(`traits`, `fit_body`): adaptive thinking, effort levels, no sampling parameters
or forced tools. Claude signs its thinking for everything before it (system
prompt, tools, blocks), and since the 5.6 models the API refuses a request where
any of that changed. So a history must only ever grow:

- `batch::pack_in_order` notes the order of a reply's thinking, text and calls,
  and `batch::put_calls` restores it, in requests and in the saved session.
- Tool errors get their `Error:` prefix when they are made, not when the
  session is read back.
- What still changes the start (a resumed session's new system prompt, old
  images left out) is refused once; `AnthropicClient::history_edited` then has
  the API drop the thinking that no longer fits, for the rest of the turn.

`rusty-claude-cli/tests/claude_thinking.rs` runs ene against a server that checks
this the way the API does.

A `refusal` stop reason becomes `ApiError::Refused`, which ends the turn.

Reasoning goes back to a model between the steps of the running turn: as text to
local and interleaved models, as the original reasoning items over the Responses
API (carried as the thinking block's signature, `responses:{model, items}`), and
signed to Anthropic, which is never sent anyone else's. The engine library forgets
thinking without a signature, so `ene-engine/src/provider.rs` marks it
(`UNSIGNED`) until it is sent; neither mark nor items are saved in the session.

`api/src/http_client.rs` builds every `reqwest` client:

- `ENE_API_CONNECT_TIMEOUT` (default 30 s) bounds connecting.
- `ENE_API_REQUEST_TIMEOUT` (default 300 s; 1800 s for local servers, i.e.
  Ollama and localhost/private-network base URLs) is an **idle read
  timeout**: the longest wait for the next piece of data. A stream that keeps
  producing chunks is never cut off, however long it runs. Local servers get
  the longer default because Ollama sends a tool call in one piece once it is
  complete, so a slow GPU writing a large file is silent for minutes.
- On the engine, `ene_engine::watch` adds a **stall timeout** before a
  reply's first chunk (60 s; 900 s for `local/`; `ENE_STALL_TIMEOUT_SECS`):
  the first stall is retried by Infinity, a second in a row ends the reply.
  After the first chunk, each next one has 300 s (`REPLY_SILENCE`) or the
  stall timeout, if longer. `ene-session/src/quiet_progress.rs` says on stderr
  what a turn nothing is drawn of is waiting for.
- Proxies come from `HTTP(S)_PROXY`/`NO_PROXY` or the `proxy_url` setting.

`ApiError::Http` prints reqwest's whole source chain, because reqwest reports
any body-read failure (including timeouts and dropped connections) as
"error decoding response body".

## Local context budgets

For `local/` models the window comes from the server itself:
`api/src/providers/local_window.rs` asks llama.cpp's `/props?model=<id>` (next
to the `ENE_LOCAL_BASE_URL` API root; the model id lets a router-mode server
answer for that model) for `n_ctx`, caches it per model for 30 s, and falls
back to `ENE_CONTEXT_WINDOW` for servers without `/props`. From it,
`max_tokens_for_model` asks for a quarter of the window as the reply budget
(instead of 64K, which let a reply run until the window was full), and
`build_runtime_with_plugin_state` sets the auto-compaction threshold to what
is left of the window after the reply budget and a 1/16 margin (about 69%)
unless `/autocompact` or `CLAUDE_CODE_AUTO_COMPACT_INPUT_TOKENS`
set one. After a turn, `ConversationRuntime::auto_compact` compacts the
session when the turn's last request (its input plus the reply) reached the
threshold. Within a turn the same threshold is `EngineConfig::compact_at`:
see "Compacting a running turn" below.

A reply that stops at the token limit (`max_tokens` / `length`) is noted by
`EneModelProvider` in the reply's `ReplyFlags` (Infinity's final chunk has
no stop reason). The reply check then does not run a last tool call whose
input is unfinished JSON (the thread is told to send less per call), and a
text-only reply is continued with a reminder, up to 3 times in a row,
instead of ending the turn silently.

## Context-window recovery

**Harness hooks** (`ene_engine::harness`, `docs/harness-hooks.md`): when
`ENE_HARNESS_DIR` (or the user setting `harnessDir`) names a directory, its
executables run at five points of a turn: `init_context` (engine,
added like an attachment), `hint` (`EnePrompt::invoke_model`, added to the
one request), `check_action` and `recover` (`ToolHost::run`, around the
permission check and after the turn guards), `pre_stop` (`Chat::stop_hook`, after
the user's `Stop` hooks, two holds a turn at most). JSON in and out; a failing
hook is skipped. Its `skills/` come before all other skills and are never
expanded (`runtime::harness_files`). `EngineConfig`'s constructors pick the harness up, so
sub-agents use it too.

`ene_engine::provider::error_class` maps a context-overflow error
(`ApiError::is_context_window_failure`: `context_window`,
`exceed_context_size`, llama.cpp's "Context size has been exceeded") to
Infinity's `ErrorClass::ContextOverflow`. Infinity then recovers in one of
two ways (`recover_from_overflow` in `infinity-agent-core`): when the only
new input is one tool result, it is replaced with a "too large" placeholder
and the completion retried; otherwise pending tool results are settled as
interrupted, new user input is dropped and the completion fails. The
engine notices that failure (`ene_engine::watch` records the overflow, and
`TurnOutcome::context_overflow` is set when the root's completion then
fails); the CLI compacts with `ConversationRuntime::compact_after_overflow`
(as if the session filled the threshold, with a quarter of it assumed for
the prompt and tools) and runs the turn once more. Overflow is mostly
prevented rather than repaired: `ConversationRuntime::auto_compact` compacts
the session after a turn, and between the steps of a long one.

**Compacting a running turn.** Before each request of the root thread,
`ene_engine::pause::ContextPause` adds the size of the last request and reply
to an estimate of the new tool results. At `EngineConfig::compact_at` tokens
`EnePrompt` answers with an empty reply instead of asking the model:
Infinity keeps the results in the history, has nothing left to do, and the
run ends with `TurnOutcome::context_full`. `Chat::run_on` then compacts
the session and the turn runs on with `COMPACTED_CONTINUE_PROMPT` (the
REPL, `-p` and the desktop app all go through it). A run's first request is
never held back, and pausing is turned off for the rest of the turn when
nothing could be compacted or when two runs in a row were full again within
two replies. Infinity has a compaction of its own at 3/4 of the window, but
it goes by `ModelEntry::context_window`, which is the 200k default for a
`local/` model: it never ran for those, and a 64k window filled up until every
reply was cut off. Sub-agents (`ene_engine::subagent`)
pause the same way.

`EngineConfig::gate` works the same way for the limits of a one-shot prompt
(`ene_session::limits`): it is asked before each request, and once it says no
every thread gets an empty reply, so the turn ends with its results kept
(`TurnOutcome::gated`). The conversation's gate counts replies (`--max-turns`)
and checks the budget; sub-agents get a gate for the budget alone, through
their provider. Spending comes from `api`'s usage hook, which sees every model
call of the process. `--json-schema` is outside the engine: the answer is
checked after the turn, and a wrong one starts another turn.

Auto-compaction sizes what it keeps: it estimates the prompt overhead
(system prompt, tools) from the last request and keeps 4, 2 or 1 recent
messages, cutting large kept tool results last, until the request lands
halfway between that overhead and the threshold. A fixed 4 messages stayed
over the threshold on a 32k window and compacted on every step. Merged
summaries carry earlier user requests and key files once each and drop
per-chunk bookkeeping, so they stay bounded. Each compaction summary carries
a "Work done so far" list (one line per tool call: tool, path or command,
outcome) across later compactions, so a model on a small window still knows
which edits and builds it already did. The window comes from
`known_context_window`: `api::local_context_window` for `local/` models, else
`api::model_token_limit`, else `api::hosted_context_window` (the models.dev
catalog in `api::providers::catalog`, cached in `~/.ene/cache/`, then the
provider's `/models` list). The same catalog supplies the OpenAI-compatible
providers that `api::all_hosted_providers` lists after the built-in and custom
ones (`catalog_hosted`, loaded only when a model prefix is not otherwise
known).

Compaction never splits an assistant tool-use message from its tool result.

Text ene sent itself (`turn_guards::user_words`: `<system-reminder>` blocks,
notes about cut-off replies) is left out of the summary's user requests,
current work and timeline, and marked as an automatic note in the transcript a
model summarizes. A "tool call was cut off" note used to be carried on as the
user's latest request.

Automatic compaction (`ConversationRuntime::auto_compact`) runs after each
turn, or pause in one, when the last request (its input plus the reply) reached the
threshold: 100,000 tokens by default,
`CLAUDE_CODE_AUTO_COMPACT_INPUT_TOKENS` to change it. If it summarizes away the
turn's prompt, that prompt is appended verbatim to the summary message.

**What the summary must not lose.** Beside the model's summary, compaction
records the task itself from the messages (`runtime/src/task_state.rs`):
what the user wrote, the task list, commands already run, what failed and was
not solved, files changed with a SHA-256, and the last checks with whether
code was edited since. It is versioned, saved in the session's `session_meta`
record (`task_state`, secrets masked) in the same atomic write, and merged by
the next compaction. A damaged or missing record is made again from the
transcript. When a session is opened and a file it changed is different from
the record, the next prompt says so.

## Permissions

`runtime/src/permissions.rs` decides whether each tool call may run:

1. Every tool declares a required mode (`read-only`, `workspace-write`,
   `danger-full-access`); the session runs in one of these modes.
2. `required_mode_for_input` raises the requirement from the input:
   - file-writing tools aimed outside the current directory need full access;
   - bash commands are classified by content: read-only commands need
     `read-only`, privileged (`sudo`, `doas`, …) or destructive (`rm`, `dd`,
     `mkfs`, `kill`, `git reset --hard`, `git push --force`, recursive
     `chmod`, …) ones need full access, everything
     else `workspace-write`. Every command in a chain, pipeline or `$(…)`
     subshell is checked.
3. `allow` / `ask` / `deny` rules from config override the mode. `deny` and
   `ask` bash rules match any command inside a chain; `allow` rules only
   match the whole command, so they can never widen access by accident.
4. If the call needs more than the current mode, `CliPermissionPrompter` asks:
   yes, for this session, always in this project, everything (autonomous) or
   no. The session and project choices remember the
   tool plus, for bash, the first two words of the risky command (`sudo
   emerge`), so it doesn't also approve `sudo rm`.
   Project approvals are in `~/.ene/project-approvals.json`, by folder
   (`ene-session/src/project_approvals.rs`). An autonomous run chosen there
   answers the turn's later questions; `adopt_autonomous` switches to full
   access when the turn ends.

`permissions.bashApproval: "risky"` limits bash prompts to privileged or
destructive commands.

`autoMode.hard_deny` rules are checked right after `deny` and always refuse;
`autoMode.soft_deny` rules, checked once the allow rule is known, prompt
("allow anyway?") unless an allow rule matched. Rules on `mcp__*` tools may
match one argument (`(key:glob)`, `PermissionRuleMatcher::Param`), and
`WebFetch(domain:…)` a URL host (`Domain`).

### Hooks

`runtime/src/hooks.rs` runs every hook event through one path
(`HookRunner::run_call` with a `HookCall`: event, subject for matchers, env,
JSON payload). Tool events are run by `ene-engine/src/tools.rs`;
`UserPromptSubmit` (may block the turn: `TurnOutcome::blocked`, or add
context with the prompt's attachments) and `Interrupt` by
`ene-engine/src/engine.rs`; `PreSkillShellCommand` by
`tools/src/skill_shell.rs` when the Skill tool expands a skill's
`` !`command` `` lines. The session's events are the CLI's
(`ene-session/src/session_hooks.rs`): `SessionStart`, `SessionEnd`,
`PreCompact`, and `Stop`, which starts another engine turn with the hook's
reason (the engine itself knows nothing of it); `SubagentStop` does the same
in `tools/src/agent.rs`. `HookedPrompter` there wraps the terminal's or app's
permission prompter: `PermissionRequest` hooks may answer first, then
`Notification` hooks hear that the user is asked. Each hook carries its `onFailure`
and `timeout`. `runtime/src/hook_kinds.rs` runs the kinds that are not a command ene
waits for: `http`, `prompt` and `async`. The runtime crate has no model client, so
`ene-session/src/hook_judge.rs` answers prompt hooks (`runtime::set_hook_asker`).
`disableAllHooks` and `disableSkillShellExecution` are `USER_WINS_FLAGS` in
`runtime/src/config.rs`: a user-level `true` survives the merge.

## Prompt assembly and memory

`runtime/src/prompt.rs` builds the system prompt from:

- the built-in instructions and environment section;
- user-level instruction files: `~/.ene/CLAUDE.md`, `~/.ene/AGENTS.md`, and
  Claude Code's `~/.claude/CLAUDE.md` and `~/.claude/rules/`
  (`config::claude_config_home`, `$CLAUDE_CONFIG_DIR`);
- `@path` imports in any of these files, followed up to 5 levels;
- project instruction files up to the git root (`CLAUDE.md`, `ENE.md`,
  `AGENTS.md`, `.ene/…`, `.claude/CLAUDE.md`), rule directories
  (`.ene/rules/`, `.ene/rules.local/`, `.claude/rules/`; files with `paths:`
  come with the first matching tool call instead: `path_rules.rs`,
  `context_hints.rs`) and imported rules from other tools
  (Cursor, Copilot, Windsurf, …; `rulesImport` setting);
- git status and the diff. A diff over 8,000 characters is replaced by
  `git diff --stat`, so it can't fill a local model's whole context;
- auto memory (`runtime/src/memory.rs`): instructions for keeping memories
  plus the project's `MEMORY.md` index (cut at 200 lines). The model writes
  memory files itself with `write_file`/`edit_file`; `permissions.rs` treats
  the memory folder as inside the workspace, so changing a memory never asks.
  Off with `autoMemoryEnabled: false` or `ENE_AUTO_MEMORY=0`.
  Provenance (`runtime/src/memory_provenance.rs`): the engine's tool host
  notes results of untrusted tools (web, browser, downloads, MCP) and of
  commands that fetch from another machine (`remote_fetch.rs`: `curl`,
  `wget`, …) per user turn (`begin_turn` / `note_tool_result`). They are
  recorded on the session (`Session::untrusted_sources`, in its
  `session_meta` record; `record_in`), so compaction, a resume or a
  sub-agent's report does not lose them. Security findings are shared the same way, in
`runtime::findings`: an engagement's findings live in
`<project>/.ene/findings.json` (owner-only), one entry per `(target, risk)`,
written under an exclusive `flock` through a temp file and a rename so
concurrent threads and separate ene processes never lose a write and a corrupt
file is reported, not overwritten. The code — not the model — stamps the id,
agent and timestamps; a `confirmed` finding needs evidence that resolves inside
the project, a `ruled_out` one names its control. The `RecordFinding`,
`UpdateFinding`, `ListFindings` and `GetFinding` tools go to general-purpose
and custom agents (read-only ones to Explore/Plan/Verification); `GetFinding`
and `ListFindings` show the Verification sub-agent only the target and steps,
enforced in code, and reading a finding is an untrusted source
(`memory_provenance`). A short findings summary rides the post-compaction
message. A memory file written while any
  are in context gets a `quarantine:` frontmatter line (`after_write`;
  `MemorySnapshot` finds the ones a command wrote);
  the learning review's memories likewise when the reviewed conversation
  holds untrusted results (`learning::apply_review_from`). The rendered
  index leaves quarantined memories out until `/memory approve`.
  A second folder, `~/.ene/memory/`, is shared by all projects.
  `memory_recall.rs` ranks memories against each prompt and the CLI puts the
  matching ones in front of it. Learning reviews that failed wait in
  `~/.ene/learning/queue/` (`learning_queue.rs`).

- the skills list (`learning::skills_section`): every skill the Skill tool
  can load, learned ones marked.

With the learning loop on, the memory section tells the model to save only
on explicit requests (`memory::WHEN_TO_SAVE_WITH_REVIEW`), since the review
files the rest.

Plan mode (`/plan`) appends a "read-only investigation, reply with a plan"
section and switches the permission mode to read-only until `/plan off`.

### Learning loop

`runtime/src/learning.rs` holds the deterministic part: which turns are worth
reviewing (`TurnSignals::from_messages`, `should_review`), the review
instruction (`review_prompt`), parsing the model's JSON (`parse_review`),
applying it with validation and a strict-scope `threats::scan`
(`apply_review`), the journal behind `/learn undo` and the ledger of skill
use and sessions behind the curator (`record_session_start` archives learned
skills unused for 40 sessions; `record_skill_use` is called by the Skill
tool). The ledger also holds the reviews' verdicts on the memories and learned
skills a turn had (`Worth`, `record_verdicts`): `memory_recall.rs` ranks by
them and leaves out what misled, and the curator archives such skills. `ene-session/src/learning.rs` runs the review in a background
thread after `run_turn` (`after_turn`): it takes the last request from
`SIDE_CONTEXT` (its model, tools and system prompt, so a local server's
prompt cache is reused), sets its messages to the whole conversation plus the
instruction, sends it to `auxiliaryModel`
or the main client, and is cancelled by the next `run_turn`
(`learning::cancel`). Results are queued as notices and printed before the
next prompt (at once in full-screen mode).

### Goals, forks and per-turn context

`/goal` (`claude_commands.rs::pursue_goal`) saves the goal in
`~/.ene/goals/<session>.txt` (`[fresh] ` marks `--fresh`), loads it when the
session changes (`sync_goal_with_session`), and stops on `GOAL MET` or on two
`GOAL BLOCKED:` rounds in a row; `--fresh` rounds switch to a new session
first (`start_goal_round_session`). `with_job_notices` prefixes each user
message with background-job notices, `prompt::InstructionWatch::changes`
(instruction files edited since the system prompt was built) and
`prompt::time_reminder` (every 10 minutes). `run_turn` hands the finished
conversation and system prompt to `tools::set_fork_seed`, which a `fork`
Agent starts from; it also calls `step_stats::begin_turn`, and the engine's
turn view (each completion's start, first token and usage) and the tool
executor feed `step_stats` for `/stats`. Tools added
here: `ExternalAgent` (`tools/src/external_agent.rs`, a `claude -p` or `codex
exec` child in its own process group, stopped through `runtime::turn_aborted`)
and `apply_patch` (`tools/src/apply_patch.rs` parses and applies hunks;
`lib.rs::run_apply_patch` checks every file before writing any).
`tool_images::attach_tool_images` keeps a result's text and images within one
token budget.

Custom agent definitions: `commands::custom_agents`/`find_custom_agent`
read them (body, `tools:`, `model:`) from the roots `/agents` uses;
`tools::execute_agent_with_spawn` treats any `subagent_type` outside
`BUILTIN_SUBAGENT_TYPES` as one, building its system prompt with
`build_agent_system_prompt_with_role` and its tool set with
`custom_agent_tools` (Claude Code names mapped to ene's). `isolation:
worktree` runs the agent on a thread with a current directory of its own
(`unshare(CLONE_FS)`, Linux; its engine's threads and commands inherit it). The CLI lists them
in the system prompt (`custom_agents_section`).

### Turn guards

`ene_engine::guards::TurnGuards` is shared by a turn's tool host, provider
wrapper and control loop, with state per thread (the helpers live in
`runtime::turn_guards`). Before a call (`ToolHost::run`, after hooks and the
permission check): the repeated-result check (`RepeatGuard`,
`REPEATED_CALL_LIMIT`; a call sent again after it was blocked gets
`blocked_again_note`, and `BLOCKED_REPEAT_STEPS_LIMIT` such calls in a row end
the turn with a closing assistant note; `compact::collapse_repeated_cycles`
keeps such a cycle once in both compaction summaries), `FailureGuard`
(notes, then blocks, calls that keep failing) and the broad-search warning.
After a call: failure notes, `threats::tool_result_warning` for web/MCP
tools, `context_hints::ContextHints` (subdirectory instruction files, shared
across a session's turns through an `Arc<Mutex<…>>` the CLI keeps), a short
note in place of a read the conversation already holds, and, on the root,
background jobs that finished. After a reply (`ene_engine::reply`): an
empty reply is requested once more; `is_repetition_dominated`/
`is_runaway_repetition` mark a looped reply, whose text is replaced with
`REPETITION_NOTE` in later requests and in the session and which is not
continued; cut-off replies are continued; `VerifyGuard` sends one reminder
before a root turn that edited code ends unchecked (`verifyOnStop`). Tool
input is repaired in the stream (`api::repair_json`) and coerced to the
tool's schema in `tools::coerce_tool_input`; `api::providers::think_scrubber`
moves inline `<think>` blocks of OpenAI-compatible streams to thinking, and
`runtime::text_tool_calls` turns tool calls a local model wrote as text
(Hermes `<tool_call>` JSON, Qwen3-Coder `<function=…>`) into calls when the
reply has no native call (their markup is left out of later requests).
`tool_spill`
saves long output (bash over 16 KiB, capped results) under
`~/.ene/tool-output/`, which `classify_read_path_permission` treats like the
workspace. `ExecuteCode` (`tools/src/code_exec.rs`) serves read-only tools to
a Python script over a Unix socket in a temporary folder of the working
directory, the only place the sandbox lets the script reach.

`tools::workflow` runs its scripts through the same `code_exec::run_script`,
on a thread of its own with its own stop signal. Agent results go to a journal
keyed by prompt, agent type and model; a resumed run replays the script and
answers those calls from the journal. The CLI's `panes.rs` draws the live view,
and the panes plugins declare (`PluginPaneManifest`), in the renderer's
file-panel slot; `voice.rs` is `/voice`, with recognition in `tools::media`.

## State on disk

| What | Where |
|---|---|
| User config home | `$ENE_CONFIG_HOME`, else `~/.ene/` |
| User settings (theme, provider, …) | `~/.ene/settings.json` (mode 0600); written in one step (`runtime::write_atomically`), and never when what is there cannot be read (`settings_to_change`) |
| Account sign-ins (OpenCode, ChatGPT) | `~/.ene/credentials.json` (mode 0600). `api/src/providers/opencode.rs` runs the OAuth device flow and reads the token per request; refresh tokens work once, so refreshes hold `credentials.lock` across ene processes. `chatgpt.rs` keeps every registered ChatGPT account there and a random id of this machine; its sign-in is OAuth with PKCE and a loopback callback, its lock `chatgpt.lock` |
| Prompt history | `~/.ene/history.jsonl` |
| Usage log | `~/.ene/usage.jsonl` (mode 0600): every model call's tokens, written by `usage_log.rs` through `api::set_usage_hook`, which `ProviderClient` calls when a reply ends or is cut short |
| Event logs | `~/.ene/events/<session>.jsonl`, written by `runtime/src/event_log.rs`: figures and names with credentials masked, at most 1 MB a session and the newest 100 sessions; `/inspect` reads them (`ene-session/src/inspect.rs`) |
| Auto memory | `~/.ene/projects/<project path, non-alphanumerics → ->/memory/` (`$ENE_CONFIG_HOME/projects/…` when set), Claude Code's format but ene's own folder (`MEMORY.md` index + one file per memory) |
| Sessions | `.ene/sessions/<hash of the workspace path>/` in the workspace (JSONL, resumable with `--resume`), with a `.gitignore` that ignores them. After a rename `SessionStore` (`runtime/src/session_control.rs`) also takes sessions from the project's other hash folders whose recorded path is gone, and rebinds them when loaded |
| Checkpoints | Shadow git repo `~/.ene/checkpoints/<hash>.git` whose work tree is the project; the project's own `.git` is never touched. Disabled for `$HOME`, `/`, huge folders, missing git, or `ENE_SNAPSHOTS=0` |
| Background jobs | In memory (`runtime/src/background_jobs.rs`); output buffered up to 1 MB per job; killed when the REPL exits |
| Project config | `.ene.json`, `.ene/settings.json`, `.ene/settings.local.json` (see [`USAGE.md`](./USAGE.md#config-file-resolution-order)); only presentation keys apply until trusted |
| Project config trust | `~/.ene/trusted-project-configs.json` (mode 0600): canonical path → SHA-256 of the parsed file, written only by `ene trust` and user edits through ene (`runtime/src/project_trust.rs`) |
| Known workspaces | `~/.ene/workspaces.txt`: every folder ene started a session in, for the desktop app |
| Desktop app state | `~/.ene/desktop.json` (projects, chat titles, which sessions the app started, preferences, scheduled tasks); `~/.ene/desktop.pid` (the running app, `ene --web` or the desktop window: `ene --run-due-tasks`, run by `~/.config/systemd/user/ene-scheduled-tasks.timer`, leaves tasks to it; see `ene-desktop/src/headless.rs`); `~/.ene/web-token` (mode 0600, the web app's access token); `~/.ene/web-uploads/` (files attached in the web app); project instructions in `<folder>/.ene/instructions.md`; skills, MCP servers and turned-off tools go to ene's own `~/.ene/skills` and `~/.ene/settings.json` |

## Web app (and the optional desktop window)

`ene --web` (crate `ene-web`, linked into the `ene` binary) serves the chat
app to a browser. The server holds the state; the page (`ene-web/assets/`,
plain JavaScript, no libraries, so it works offline) shows it:

```
browser ──GET /api/state, /api/chat/:id──▶ ene-web (axum, one Mutex<Web>)
        ◀──────── /api/events (SSE) ─────  │  per chat: ene desktop-agent
        ──POST /api/chat/:id/send …──────▶ │  (JSON lines on stdin/stdout)
```

- `state.rs` (`Web`): open chats, sessions on disk, projects, preferences,
  Settings and scheduled tasks. Agent events update a chat and go out on the
  event stream; streaming text is coalesced and flushed every 80 ms. Every
  chat event carries the chat's `seq`, and a snapshot carries the `seq` it was
  taken at, so a page that fetches a chat skips events it already has.
- `render.rs`: replies become HTML on the server with pulldown-cmark; code is
  highlighted by syntect with CSS classes (Solarized dark/light, `/hl.css`),
  mermaid blocks become `<img>` data URLs from `mermaid-rs-renderer` (both
  themes; an unfinished block in a streaming reply stays code), both cached by
  content. Raw HTML is escaped, links keep only http(s)/mailto/in-page targets,
  local images and file links go through `/api/file`.
- `server.rs`: access control. The token (`~/.ene/web-token`) arrives once
  as `/?token=` and becomes an HttpOnly SameSite=Strict cookie; the Host header
  must be one the server listens as (DNS rebinding); POSTs need `X-Ene: 1`
  and a same-origin Origin (CSRF). Pages get a strict CSP (`script-src
  'self'`); `/api/file` serves media as itself and everything else as
  `text/plain`, under `CSP: sandbox`.
- `lib.rs`: binds 127.0.0.1:8787 (or the next free port, or reuses a running
  instance), sets `ene_desktop::agent::set_ene_program(current_exe)` so
  agents, `__list-models` and scheduled runs use this ene, refreshes sessions
  and models every 8 s, runs due tasks every 30 s, and ends every agent on
  Ctrl+C or Quit.

The VS Code extension (`editors/vscode`) shows the same page. It does not
frame it (the CSP forbids that, and the cookie would not be sent):
`extension.js` fetches the page's files with the cookie and puts them in its
webview, and `media/bridge.js` replaces `fetch`, `EventSource`, picture
sources and links with messages the extension relays to `/api`. The `change`
event (a file before and after an edit) is for its list of changed files; the
page ignores it.

The non-GUI core is crate `ene-desktop` built as a library: `agent.rs`
(one `ene desktop-agent [--resume <session.jsonl>] [--incognito]` per chat,
`ene-tui/src/desktop_agent.rs`), `sessions.rs` (reads session files,
so terminal sessions appear too), `store.rs` (`~/.ene/desktop.json`, model
choices), `settings.rs` (edits ene's `settings.json`: `mcpServers`,
`permissions.deniedTools`, keeping a `.bak`; installs skills) and
`headless.rs` (scheduled tasks via `runtime::scheduler::CronSchedule`, the
systemd timer, `ene --run-due-tasks`). Each turn of the agent runs on the
engine with `Chat`'s `engine_config` (`desktop_engine_attempt`);
`EngineView` turns the engine's events into the app's (`text`, `thinking`,
`tool_call`, `tool_result`, child replies as `notice`),
`DesktopPermissionPrompter` sends approvals to the app and waits for the
answer, and `cancel` trips the turn's `HookAbortSignal` like Esc.

`--incognito` clears the session's persistence path and removes the file
`Chat::new` wrote, and the turn skips `persist_session`, so nothing reaches
disk. The agent adds a system-prompt section telling the model it can show
images with Markdown and that commands have no terminal.

Retired code lives in `rust/crates/deprecated`, which `rust/Cargo.toml`
excludes from the workspace: the iced desktop window, the `X11` and
`COM` tools and code nothing called. Nothing there is compiled, linted or
tested; its README lists what is in it and why.

## Checkpoints and undo

`LiveCli::run_turn` wraps every REPL request in `begin_checkpoint` /
`finish_checkpoint`. Each request that changes any file gets a before/after
commit in the shadow repo, so `/undo` and `/rewind [n]` can revert edits made
by any tool, including shell side effects, even after a restart. `/diff` uses
the session's first snapshot as its baseline.

`runtime::snapshots` keeps the shadow repo usable across crashes and
sessions. Every write holds an OS lock on `<hash>.lock`, which git gets as its
stdin, so it is held until git ends even if ene is killed. Lock files git
itself left behind are therefore stale and removed. A snapshot that fails
mends the repo (empty objects and the index are made again, the branch goes
back to the newest readable commit) and tries once more; an unreadable repo is
renamed to `<hash>.broken`. `trim`, at most once a day after a request, marks
the oldest kept commit in git's `shallow` file, so the kept commits keep their
ids, and runs `git gc`. It also removes the repos of projects whose folder is
gone and that were unused for 30 days.

Memory folders and shadow repos are named after the project's path.
`runtime::project_rename` finds a renamed project's old path in the sessions
inside it, by the rule `SessionStore` uses (the recorded path is gone): the
shadow repo is taken over when the new path has none yet, and memories are
moved, or merged, when a session starts.

## Approvals

`ene_session::approvals` remembers what was approved in this process and is
shared by the terminal prompt, the web app and editors. An "always" covers a
tool, the command words of `runtime::bash_approval_key`, or, for a command
that destroys something, that exact command and folder. A plain "yes" lasts
for the session only for `STEP_TOOLS`, and only when the permission mode asked
(`PermissionRequest::by_mode`), not a rule or hook.
`runtime::shell_targets` works out the full paths shown for deletions; it
decides nothing.

## Background jobs

`/tasks` (`repl_commands::task_rows`) lists shell jobs, sub-agents
(`tools::list_agents`; each run gets a `HookAbortSignal` in
`SubagentTurn::abort`, which `/tasks stop` sets and the engine runner joins
with the parent turn's), scheduled tasks and the `/loop` wake-up.
MCP servers' notifications are handed to `runtime::mcp_events` while ene
reads their responses; resource updates become background notices.
`runtime::otel` exports events as OTLP/HTTP JSON log records from a
background thread when `ENE_ENABLE_TELEMETRY=1`.

`bash` with `run_in_background: true` registers the process in the global
job registry instead of waiting for it. The model reads output with
`BashOutput` and stops jobs with `KillShell`; the user does the same with
`/tasks`. When a job exits on its own, a notice is prepended to the next
prompt so the model learns about it.

## Documents

The file tools route by extension through the `documents` crate. Reading turns
spreadsheets into tables with cell addresses, Word/PowerPoint into
markdown-like text, PDFs into pages and notebooks into cells with outputs.
`write_docx` builds Word files from markdown, `write_pptx` builds decks from
slide specs, and `write_xlsx` edits workbooks in place.

## Testing

- Unit tests live inline (`#[cfg(test)] mod tests`) at the end of each file.
- `rusty-claude-cli/tests/` runs the real `ene` binary against
  `mock-anthropic-service`. `output_format_contract.rs` pins the JSON
  contract of every subcommand.
- `rust/mock_parity_scenarios.json` drives the parity harness
  ([`rust/MOCK_PARITY_HARNESS.md`](./rust/MOCK_PARITY_HARNESS.md)).
- Env-mutating tests take the crate's env lock.

## Stateful command actions

`commands::SlashCommand::LocalAction` routes the additional REPL operations to
`ene-tui/src/command_actions.rs`. Legacy report variants remain available
for `--resume`; mutation dispatch is limited to the live REPL. The settings layer
validates assignment batches before writing, preserves unrelated JSON keys, and
atomically replaces `.ene/settings.local.json`. Theme, model, and permission-mode
edits update live state; rebuilding the runtime reloads permission rules, memory,
plugins, and MCP discovery. MCP enablement uses the boolean map `mcpServerStates`:
project-local `true` can override inherited `false`, unlike additive array settings.
Disabled servers are filtered before transport construction and tool discovery.
`McpServerManager` (`runtime/src/mcp_stdio.rs`) holds each enabled server as an
`McpConnection`: a spawned stdio process, an `McpHttpClient`
(`runtime/src/mcp_http.rs`, Streamable HTTP: one POST per JSON-RPC message,
JSON or SSE answers, `Mcp-Session-Id` echoed, headers expanded at connect time
and marked sensitive), or an `McpSseClient` (`mcp_sse.rs`, the older HTTP+SSE:
one GET stream carries all answers, and is looked at before each call so that a
closed one is reopened before anything is sent), or an `McpWsClient`
(`mcp_ws.rs`, `"type": "ws"`: the HTTP client's request upgraded to a
WebSocket, one text message per JSON-RPC message). Discovery, the tool index and `tools/call` are shared;
SDK servers are listed as unsupported. MCP tools are
deferred behind `ToolSearch`, which the engine always registers, even when
`--allowedTools` does not name it.

Artifacts stay under `.ene/artifacts`; attachment resolves canonical paths to
reject traversal and symlink escape, enforces a 1 MiB UTF-8 limit, and persists the
attached text in the session. Generation/reference commands send explicit prompts
through the normal tool and permission pipeline. Account commands launch fixed
HTTPS destinations as process arguments and never send conversation state.
External editors temporarily release the full-screen renderer and restore it on
return. The line editor's optional Vim mode implements insert/normal state and a
small documented motion set without changing Ctrl-key handling.

Requests a server sends while ene waits for its response (`elicitation/create`,
`ping`) are answered in the same read loops by `runtime::mcp_elicitation`; the
CLI sets the handler that asks the user (`mcp_questions.rs`), and only then is
the `elicitation` capability announced. `mcp_elicitation::within` is the tool
time limit, which stands still while a question is open.

## Shell sandbox execution

`runtime::sandbox` builds a Bubblewrap mount/user/PID sandbox and probes the
requested setup using the same launcher as execution. Filesystem status is active
only after that probe succeeds. The default is a read-only host root with a
writable workspace and private temporary storage; configured allow-list roots
are canonicalized and must exist. Network isolation is probed with `--unshare-net`
when requested. Missing backends, invalid mounts and denied namespaces fail
closed. There is no unshare/plain-shell fallback or fake-root Portage environment.

As in Claude Code, the sandbox confines writes, not reads: the environment and
readable host files are inherited, unless `sandbox.hideSecrets` is set. Then
bwrap gets `--clearenv` with a short allowlist, and `HOME_SECRETS`,
`XDG_RUNTIME_DIR` and the reachable host sockets are covered (tmpfs, or
`/dev/null` for files) before the writable roots are bound. Mounts are applied in order: read-only root,
writable roots, then the paths that execute later outside the sandbox
(`.git/hooks`, `.git/config`, `.envrc`, ene's project config) read-only inside
each writable root. The file-writing tools run in ene itself, so
`PermissionPolicy` requires full access for writes to those same paths.
`sandbox.filesystem.ask` paths are masked last, with something of mode 0, so
that opening them fails. `runtime::sandbox_ask` asks before a command that
names one, or after one that was refused there, through a handler the CLI
sets; a refused command is never rerun by ene itself.

`sandbox.excludedCommands` (`SandboxConfig::excludes`) runs a command on the
host when every simple command in it starts with an entry. It and prefix allow
rules split the line with `runtime::simple_commands`, which gives up, so grants
nothing, on what it cannot follow; a sandboxed command
that fails on a refused write gets a note telling the model to request a host
run (`dangerouslyDisableSandbox`).

Project config files are gated in `ConfigLoader` (`project_trust`): until the
user approves a file's exact content, only presentation keys are merged, so a
cloned repository cannot turn the sandbox off or add hooks and MCP servers.
Project skills use the same store (`ProjectSkillFile`): a skill can grant itself
`allowed-tools: Bash`, so `tools/src/skill_trust.rs` holds back the inline
commands of one that is not the user's own until its content is approved.

`runtime::git_command` (`runtime/src/git.rs`) is how ene itself runs git. It
turns off every program a repository's own config can name; filter drivers have
free names, so it looks them up, in nested repositories too, and overrides each.
Use it instead of `Command::new("git")` (the `plugins` crate, which `runtime`
does not reach, only clones).

`default_config_home` is never relative: without `HOME` it asks the user
database (`user_home`), and without either ene exits, since a relative `.ene`
would make the project's config the user's. `ensure_home` sets `HOME` at startup
for everything else that reads it.

`PermissionPolicy` treats Bash `dangerouslyDisableSandbox: true` as a separate
host permission request, after deny rules and before allow rules/mode shortcuts.
The CLI distinguishes this prompt and binds remembered host approvals to the full
input and cwd. `ConversationRuntime` keeps Bash calls serial and installs a
private, thread-local, single-use execution scope only around an authorized call.
`execute_bash` consumes that scope after matching the typed input and cwd; direct
tool dispatch cannot manufacture approval through JSON. Scope teardown clears an
unused grant. Ordinary commands cannot weaken the configured sandbox through
per-call override fields. Background jobs use the same checked launcher.

The parent Ene process is the host executor; it is not itself launched inside the
per-command sandbox. An outer sandbox on Ene still applies to host requests.
This boundary covers Bash writes and requested network namespaces, not
confidentiality of host files; localhost stays reachable without network
isolation. Other tools retain their own permission
checks.
