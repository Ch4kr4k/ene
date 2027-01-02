# Ene release notes

## Unreleased

### 2 January 2027

**New**

- `/mode direct|coordinated|orchestrated|auto` (or `execution` in settings.json): work alone, with one helper, with several, or as fixed rules advise. Helpers then share limits on their number, tool calls, time and tokens, and only read unless you allow more. Without a mode, nothing changes. `/agents stop` stops all running sub-agents.

### 1 January 2027

**New**

- Use your ChatGPT Plus or Pro plan in ene: `/login`, **ChatGPT**, and approve it in the browser. No API key; its models are `chatgpt/<model>`, and `/model`, `/usage` and `/logout` know the plan. Setup and limits are in `PROVIDERS.md`.

**Fixed**

- `/usage` starts with the provider and model in use, and its graph of tokens per model lists that model first, marked "in use", even before its first call. Before, a new model was hard to find among the 14 days of older ones. The start screen and `/status` name the provider (ChatGPT, OpenCode, local server) instead of calling all of them "openai".
- A new ChatGPT sign-in that OpenAI gives no token for (`invalid_grant`) is done once more right away with the client it registered, as OpenAI's guide says, instead of registering another. Errors name the step (code exchange or token refresh), the HTTP status, OpenAI's reason and its request id.
- A screenshot described by a local `visionModel` no longer ends the turn with "the model sent nothing for 60s, twice in a row". The description has its own time limit, is asked for once, and a local model gets a smaller copy, does not think first and answers briefly.

### 30 December 2026

**New**

- ene opens even when the default model's provider has no API key: it says which key is missing and points to `/login` and `/model`, instead of stopping with `missing_credentials`. One-shot runs (`ene -p`) and ene desktop still report the error at once.
- `ene --autonomous` and `/autonomous`: a run that asks nothing, destructive commands included. It ends with `/autonomous off`, Shift+Tab or ene. Deny rules and hooks still refuse.
- The approval box shows the letter of each choice and has two more: always in this project (`p`, kept in `~/.ene/project-approvals.json`) and yes to everything from now on (Shift+O, an autonomous run).
- Approving a delete "always" covers later deletes inside the project folder, not just the same command. The folder itself, `.git`, links that lead out and paths with variables still ask.
- `"agents": { "maxParallel": N }` in settings.json caps how many sub-agents run at once across the whole process — workflow, background, foreground and `ExecuteCode` agents share the one limit (default 6, range 1–64). Extra agents wait in a queue instead of failing; stopping a queued agent removes it. A project or local settings file may lower your value but never raise it. `/workflows` and `/tasks` show the running and queued counts.
- Shared security findings: `RecordFinding`, `UpdateFinding`, `ListFindings` and `GetFinding` keep an engagement's findings in `<project>/.ene/findings.json` (owner-only), shared across agents and kept over compaction, resume and restarts. One entry per (target, risk); a `confirmed` finding needs evidence that is a file inside the project or saved output plus reproduction steps (the PoC); a `ruled_out` one must name the control. The code sets the id, agent and timestamps. Reading a finding counts as an untrusted source, and the verifier (Verification sub-agent) sees only the target and steps.
- A finding can carry a `CVSS:3.1` vector; ene validates and scores it (the `cvss` crate, not hand-rolled) and stores the vector, base score and severity. `/findings [list|view <id>|clear|export [path]]` views, clears, or exports the findings as a SARIF 2.1.0 report for GitHub code-scanning / ASPM tools (CVSS drives `security-severity`).
- The system prompt now frames authorized security testing as legitimate work (validate/verify/reproduce, don't stop at a shallow check), paired with strict scope discipline: the engagement scope is a whitelist, out-of-scope targets are recorded and skipped, and ene still asks before anything destructive and never weakens the sandbox, permission or scope checks.

**Fixed**

- `engagement.json` also covers hostnames that stand alone: a denied one is refused in every command (`curl forbidden.example`), and attack tools must have theirs in `allow` (`nmap out.example`). File names with a dot in such commands now need a path (`./scan.txt`).
- Pasting a long answer into a `/login` or passphrase prompt no longer fills the screen with copies of that line: it stays on one row and shows its end.
- Writing a file outside the project asks first however the tool call names the path; one spelling (`filename`), or an extra argument, got past the question. The approval box shows that path too.
- An allow rule such as `bash(git:*)` no longer approves other commands in the same line (`git status; python x.py`), output into a file, or programs whose name only starts the same (`gitx`). Such calls ask now; add a rule for the other command to approve it too.
- `WebFetch(domain:…)` rules read the address the way it is fetched, so `https://evil.com\@docs.rs` no longer counts as docs.rs.
- `sandbox.excludedCommands` no longer lets `X=rm; $X docker …`, `LD_PRELOAD=… docker …` or `docker … > file` out of the sandbox.
- `git push -uf`, `git push origin :branch`, `git push --prune` and `git branch -Df` ask like their longer spellings.
- Replies no longer fail with providers that send `"error": null`.
- Fetching a page with letters such as `İ`, or a search results page that was cut off, no longer crashes the tool.
- An API key in quotes (`OPENAI_API_KEY="…"`) is hidden in saved sessions like one without.
- Two ene windows saving a sign-in at the same moment no longer lose one of them.
- Downloads refuse a redirect from a public page to a private address, as WebFetch does.

### 27 December 2026

**You may need to change something**

- The SocialMedia tool (Instagram, Facebook, Pinterest) is retired; its code is in `rust/crates/deprecated`. An allowed-tools list that names it still works, without it.

**New**

- The settings screen opens while a reply runs (full-screen view), and its tabs, views and rows can be clicked.
- Hooks can POST the event to a URL (`"type": "http"`), ask a model (`"type": "prompt"`), run without being waited for (`"async": true`), and have a `"timeout"`.
- MCP servers over WebSocket (`"type": "ws"`).
- Claude loads a tool in the middle of a turn without losing its reasoning or the prompt cache.

**Fixed**

- Waiting for a background job's output (`BashOutput` with `wait_seconds`) ends when the job exits or goes quiet, not at its first new line.
- Background jobs in the sandbox are no longer killed a few seconds after they start or when the turn ends.
- A shell command that prints nothing for two minutes goes on as a background job instead of holding the turn (`ENE_BASH_BACKGROUND_SECS`).
- A new session or sub-thread on a local model no longer has the whole system prompt read again (about 110 seconds on Qwen4 35B); only what is new in it is.
- `ToolSearch` finds only tools the session can load and says when one is not enabled; it used to list them as found, and the model kept trying to load them. `select:` with more than five names loads them all.
- PreToolUse hooks see a call again after a harness's `check_action` rewrote it; they used to judge only the original.
- A reply that goes silent halfway is asked for again after 5 minutes, instead of holding up an unattended run until its limit.
- `-p` with JSON output says on stderr every minute what it is waiting for.
- The model is told to put independent calls in one reply and to read whole functions or files; long tasks spent most of their steps on small repeated reads.

### 26 December 2026

- `/config` opens a settings screen with the tabs Status, Config, Usage and Stats. On/off settings change in place, the others open their menu, and `/` searches. `/status`, `/usage`, `/cost` and `/stats` open it on their tab.
- `/stats` shows a calendar of the last year, streaks, and tokens per day and model.

### 24–25 December 2026

**You may need to change something**

- `qwen/<model>` and `kimi/<model>` no longer go to Alibaba DashScope: write `dashscope/<model>`. A model name that no provider claims is refused before anything is sent; it used to go to whichever provider had a key.
- The iced desktop window and the X11 and COM tools are retired; `ene --web` is the app. Their code is in `rust/crates/deprecated`, never compiled.

**Approvals**

- Browser, Pty, TaskUpdate and TaskStop ask once per session. Starting a program in Pty, or typing a risky command, still asks.
- "Don't ask again" for PowerShell and Monitor covers that exact command, job or address, not the whole tool.
- "Don't ask again" for `rm` and other destructive commands covers that exact command in that folder only, and the prompt lists the full paths that would be deleted.

**Undo and sessions**

- Checkpoints survive a crash or power cut, can be shared by two sessions in one project, say so when one fails, and are trimmed after 30 days (the newest 200 stay).
- Sessions stay out of git, and are still found after a project folder is renamed. Its auto memory and checkpoints now come along too.
- Checkpoints of deleted projects are removed after 30 days without use.

**Images**

- Every image is checked first. A damaged one is named in the text instead of failing that turn and every later one; large ones (files up to 50 MB) are made smaller; BMP files work.
- A large screenshot is no longer counted as over a million tokens and refused.

**Speed and size**

- A reply ends 150–200 ms sooner, and cloud connections are kept between turns.
- The first message after the computer slept no longer hangs for half a minute on a dead connection.
- Claude used with an Anthropic key reads the conversation so far from Anthropic's prompt cache, at a tenth of the price; every step used to pay for all of it again.
- MCP servers with more than 10 tools are listed by tool name only, which saves thousands of tokens per request with a large server connected.

**Errors and settings**

- A dead local server is reported in seconds, and retry waits of 4 seconds or more are announced.
- A failed request in the web app is shown as an error, not as "Reply ready", and editors (ACP) get it as an error instead of a normal end of the turn.
- The web app shows the tokens a chat used.
- Asked about a background job that ended with an earlier ene, the model starts it again instead of asking first.
- `settings.json` may have a trailing comma, and ene never overwrites a settings file it cannot read: one stray comma could lose all of them.
- The context figure shows what the last request really used, in the terminal and the web app.
- `/undo` and other commands sent in the web app while a turn ends run afterwards instead of going to the model.

### Earlier

- The learning loop learns from turns that ended in failures, counts whether memories and learned skills helped or misled (and drops those that mislead), and marks memories a newer one replaces.
- `Notification` hooks run when ene waits for you, and `PermissionRequest` hooks can answer an approval for you.
- Custom agents take `permissionMode` (a read-only reviewer, for example) and `effort`.
- MCP servers with the older SSE transport work (`"type": "sse"`).
- A message from another ene session is shown, with its sender; `/usage` during a reply estimates the call that is running.
- Slash commands typed without their argument open a menu (`/effort`, `/permissions`, `/mcp`, `/plugins`, `/skills`, `/rewind`, `/session`, `/config`, `/help`, …) instead of printing usage.
- A slash command that fails no longer ends the session.
- `/login` can sign in to an OpenCode Console account in the browser, filters long model lists as you type, and switches to the chosen model at once; `/logout` forgets the account.
- OpenCode is one provider, `opencode/<model>`: models in your Go subscription use it, others your balance. `/model` lists what your workspace can use, including the GPT, Grok, Claude, Gemini and SubQ models; GPT, Grok, Muse and SubQ go through the Responses API.
- `/usage` draws graphs: context per model call, and tokens per day and per model over the last 14 days.
- Costs are real: `/usage`, `/cost`, `/stats`, `/status` and the JSON output use the model's list price, and say when a model is local, in your Go plan, or has no known price (`null` in JSON) instead of pricing it as Claude.
- A usage limit that lasts longer than 30 seconds (an OpenCode Go allowance, for example) is reported at once, or the fallback model takes over; ene used to wait in silence until its stall timer ended the turn.
- A local model taking over as the fallback gets the time local models get to read their first prompt, not a cloud model's 60 seconds.
- `ene -p` fails (exit code 1, and an error in JSON) when the model's request failed, instead of printing an empty answer.
- The start screen no longer says "never asks" when `bashApproval` still asks before destructive commands.
- Every model call is kept in `~/.ene/usage.jsonl` (token counts only), which the graphs read.
- Models get their reasoning back between the steps of a turn again (local Qwen, Kimi, GLM, MiniMax, DeepSeek, …): the engine library dropped it, so they planned anew after every tool call. GPT, Grok, Muse and SubQ now get theirs too, as Responses reasoning items.
- Opening ene in a project with unapproved settings asks about them once instead of printing a warning every time.
- Added editable slash-command settings, permission rules, automatic memory controls, and sandbox toggles.
- Added MCP server enable/disable and connection refresh commands.
- Added local artifact discovery and reference prompts for designs, slides, diagrams, plugin authoring, and Anthropic API work.
- Added Rust memory diagnostics, editor launch, and VS Code/Cursor terminal setup commands.
- Added Claude Code style diffs: edits show `Added N lines, removed M lines` and numbered, syntax-coloured lines on full-width red/green rows; write and edit tools now report real hunks with context (Myers diff) instead of the whole file.
- Added the tools Monitor, EnterWorktree/ExitWorktree, ScheduleWakeup (self-paced `/loop`), ListAgents, SendMessage (resumes this session's sub-agents), PushNotification, ReportFindings, SendFeedback (local drafts), SendUserFile, EndConversation and WaitForMcpServers.
- The LSP tool now runs real language servers (rust-analyzer, pyright, typescript-language-server, gopls, clangd, …; `lspServers` in settings for others) instead of returning a placeholder.
- CronCreate tasks now run: in-session cron schedules (local time) fire as turns when the prompt is idle; TaskOutput/TaskStop also reach background shells and monitors.
- Added `/fast`, `/login`, `/logout`, `/auto-mode-setup`, `/schedule` (crontab routines running `ene -p`), `/ultrareview` and `/autofix-pr`; `/ultraplan` now runs a planning turn and writes `.ene/plans/<task>.md`.
- Clicking the "Jump to bottom" hint now jumps to the end, like Ctrl+End.
- Added the diff panel (full-screen, at least 110 columns): uncommitted changes right of the conversation, with its own scrolling and ✕; `/diffpanel [on|off]`, `ENE_DIFF_PANEL=0`. Narrower windows show a dismissible "Resize your terminal" notice.
- Fixed context-window recovery: it now continues the failed request instead of sending the prompt again (which redid the same work and overflowed every round), cuts oversized tool results (scaled to the model's window; `ENE_OVERFLOW_TOOL_RESULT_CHARS` / `overflowToolResultChars` override), skips rounds that change nothing, and reads llama.cpp's window size correctly. Its cut uses `ENE_CONTEXT_WINDOW` for `local/` models.
- Fixed Esc stopping working for the rest of a turn after a signal (Ctrl+C, a window resize) interrupted the key watcher's read.

This file records Ene changes. It is not the Anthropic Claude Code changelog.
