# Ene Manual

How to use `ene` day to day: the interactive session, keys, permissions,
slash commands, undo, settings and troubleshooting. For scripting, JSON output
and the full flag reference, see [`USAGE.md`](./USAGE.md). For how it works
inside, see [`ARCHITECTURE.md`](./ARCHITECTURE.md).

## 1. Install

```bash
git clone https://github.com/Ch4kr4k/ene
cd ene
scripts/install-local.sh          # release build, installs ene to ~/.local/bin
scripts/install-local.sh --all    # also installs ene-analog
ene doctor                       # first health check
```

With the launcher setup (a `~/.local/bin/ene` script that runs
`~/.local/lib/ene/ene` against a local llama.cpp server), use
`scripts/install-ene.sh`: it builds and installs the binary to
`~/.local/lib/ene/` and installs the launchers kept in `scripts/wrappers/`
(`ene`, `llama-gpu` and its `llama-gpu.service` user unit) through
`scripts/install-wrappers.sh`, backing up any that differ.

`PREFIX_BIN=/some/dir scripts/install-local.sh` installs somewhere else. If
`~/.local/bin/ene` is a launcher script (one that `exec`s the real binary),
the script is left alone and the binary goes to `~/.local/lib/ene/ene`.
Without the script: `cd rust && cargo build --release`, then use
`rust/target/release/ene`. Do **not** use `cargo install claw-code`, which
installs an unrelated deprecated stub.

### Coming from claw

ene was called claw until 2026-12-23. The first time it runs it moves
`~/.claw` to `~/.ene` (sessions, settings and keys included) and leaves a link
at the old path; `~/.config/claw` moves to `~/.config/ene` the same way. In a project it moves `.claw`, `.claw.json`,
`.clawd-todos.json` and `.clawd-agents` to their `.ene` names, unless they are
in git: rename those yourself with `git mv`. Existing `.ene` files are never
overwritten. `CLAW_*` and `CLAWD_*` variables are read as `ENE_*`; when both
are set, `ENE_*` wins.

## 2. Connect a model

Pick one:

```bash
export ANTHROPIC_API_KEY="sk-ant-..."                       # Anthropic
export OPENAI_API_KEY="sk-..."                              # OpenAI (or OPENAI_BASE_URL for a gateway)
export XAI_API_KEY="..."                                    # xAI
export OLLAMA_HOST="http://127.0.0.1:11434"                 # local Ollama
```

Or run `ene setup` (or `/setup` inside the REPL) for the interactive provider
wizard: Anthropic, xAI, OpenAI, DashScope or any OpenAI-compatible endpoint.
It saves to `~/.ene/settings.json` with owner-only permissions; environment
variables you set yourself take precedence over the saved key. Choose a model with `--model` or `/model`:

```bash
ene --model sonnet
ene --model qwen3:latest        # use the exact tag your local server exposes
```

To use Claude, OpenAI, OpenRouter or other cloud providers alongside Ollama,
and to switch back, see [`PROVIDERS.md`](./PROVIDERS.md).

Local servers (llama.cpp, vLLM, LM Studio) are covered in
[`docs/local-openai-compatible-providers.md`](./docs/local-openai-compatible-providers.md).

With the launcher setup, `llama-gpu` runs llama.cpp in router mode: every model
in `~/.config/llama-gpu/models.ini` (repo copy: `scripts/wrappers/llama-models.ini`)
is available, and `/model local/<section>` (e.g. `/model local/qwen4-35b-a3b-uncensored`,
or an alias of your own from `"aliases"` in `~/.ene/settings.json`) switches to
it mid-session. The server loads the model on the first request and unloads the
previous one, so the first reply after a switch waits for the load. The default
local model is OpenUncensored's Qwen4-35B-A3B Uncensored
(<https://huggingface.co/OpenUncensored/Qwen4-35B-A3B-Uncensored-GGUF>; details
in `PROVIDERS.md`). `/model`
also switches to API models (`/model sonnet`, `/model gpt-4.1`) as long as that
provider's key is exported; the history carries over. `/model` on its own
opens a searchable list of every model you can switch to, and the model you
switch to becomes the default for the next start.

`llama-gpu` runs `llama-server` from the async-prefetch llama.cpp fork
(`~/ws/src/cpp/nn/llama-abominated`, about 6–8% faster prompt processing).
`llama-gpu-switch stock` goes back to the stock build (`~/ws/src/cpp/nn/llama`)
with the same models and settings, `llama-gpu-switch fork` returns to the fork,
and `llama-gpu-switch status` shows which one is running.

## 3. Start a session

```bash
ene                               # interactive REPL in the current directory
ene "explain src/main.rs"         # one-shot prompt, then exit
ene --resume latest               # continue the last session here
ene --continue                    # the same (also -c)
ene -p "and the tests?" --continue  # one more prompt in that session, then exit
ene -C ../other-project           # run against another directory
```

`ene --resume [latest|<session-id>]` reopens that session in the REPL (with
slash commands after it, as in `ene --resume latest /status`, it runs them
and exits instead). On `/exit`, ene prints the `ene --resume <id>` line for
the session you just left. With `-p`, `--resume <session-id>` and `--continue`
run the prompt in that session and print only the answer. A new REPL in a folder with a session from the last
three days names it under the banner (its first request and age, and whether
it stopped mid-turn) with the `/resume` line that continues it: a task started
over with "continue from the folder" loses what the earlier session knew.

#### Limits for scripts

Three flags hold a one-shot prompt (`ene -p`, `ene "…"`) to limits, for
scripts and CI:

```bash
ene -p "fix the failing test" --max-turns 30 --max-budget-usd 0.50
ene -p "how many TODOs are there?" --json-schema '{"type":"object","required":["count"],"properties":{"count":{"type":"integer"}}}'
```

- `--max-turns N`: at most N model replies in the conversation. Sub-agents
  have a limit of their own (`maxTurns`).
- `--max-budget-usd AMOUNT`: ene stops once its model calls, sub-agents
  included, have cost this much. It checks before each request and does not cut
  off one that is running, so a run can end a little over. Prices are list
  prices, also for models an OpenCode Go or ChatGPT plan pays for; local models are free,
  so this never stops them (use `--max-turns`). A model without a known price
  is refused. What other programs spend (`ExternalAgent`, image generation) is
  not counted.
- `--json-schema SCHEMA`: the answer is JSON that matches the schema (the JSON
  itself, or a file). With text output only that value is printed; with
  `--output-format json` it is in `structured_output`. An answer that does not
  match goes back to the model up to three times.

When a limit ends the run, or no answer matches, ene exits with code 1. The
work done until then stays. With `json` and `stream-json` the report says why in
`subtype` (`error_max_turns`, `error_max_budget_usd`,
`error_max_structured_output_retries`) and `error`, with `is_error: true`; a run
with a budget also reports `budget_spent_usd`.

Each session file (`.ene/sessions/<workspace>/<id>.jsonl`) has two files
next to it:

- `<id>.jsonl.transcript`: every message the session ever had, oldest first.
  Compaction rewrites the session file without the messages it summarized;
  the transcript keeps them, for looking back at how a long task went. After
  a compaction the model is told where it is, to look up a lost detail. ene
  itself reads it only to restore a damaged record of the task.
- `<id>.jsonl.inflight`: the running turn's steps so far, rewritten after each
  model reply and removed when the turn's messages are saved. If ene is
  killed or crashes mid-turn, the next turn (or `/resume`) adds those steps to
  the session and says how many it recovered (a last reply whose tool calls
  never ran is left out).

Deleting a session deletes both.

A session can contain anything the model read, so ene puts a `.gitignore` in
`.ene/sessions/` that keeps the whole folder out of git (sessions committed
before that stay tracked: `git rm -r --cached .ene/sessions`). To commit
sessions on purpose, empty that file; ene does not write it again.

Sessions move with the project folder: after a rename, `--resume` and
`/session list` still find them. In a copy of a project whose original still
exists, the original's sessions are not listed.

The REPL shows a banner and the connected model, then a `>` prompt under a
dim rule. Replies stream in as rendered markdown; each tool call shows as one
line (`[bash] cargo test`, `[read] src/lib.rs`) followed by its output, and
edits show as a coloured diff. Replies and tool output keep a two-column
margin on both sides and wrap inside it; wrapped lines keep their indent,
list-bullet indent and the `|` gutter of tool output.

### Web app (`ene --web`)

`ene --web` runs the chat app in your browser: a small server inside the
`ene` binary, nothing else to install. It prints a link and opens it
(`--no-open` doesn't); **Ene** in rofi and other app launchers does the same
(installed by `scripts/install-ene.sh`). Starting it again while it runs just
opens the browser to the running one. Ctrl+C in its terminal, or **Settings >
General > Stop server**, stops it and every chat's agent.

```
ene --web                      # http://127.0.0.1:8787 (or the next free port)
ene --web --port 9000          # a fixed port
ene --web --host 0.0.0.0       # reachable from other machines (see Access)
ene web                        # the same as ene --web
```

Each chat runs `ene desktop-agent` in its working folder, so settings,
permissions, tools, models and sessions are the same as in the terminal.
Chats live in the server: reloading the page, or opening a second tab, shows
the same chats, and a reply keeps streaming while no tab is open.

- **Access:** the link carries a token (kept in `~/.ene/web-token`, readable
  only by you); opening it once stores it in the browser as a cookie, so later
  visits need only the address. Every request needs it, the server answers
  only to the names it listens as, and changes must come from the page itself,
  so other web sites can't drive it. With `--host 0.0.0.0` anyone who can
  reach the port *and* has the link can run commands as you, over plain HTTP:
  prefer an SSH tunnel (`ssh -L 8787:127.0.0.1:8787 host`).
- **Replies** are Markdown rendered on the server: syntax-highlighted code
  blocks (Solarized, language label, **Copy**), tables, task lists,
  ```` ```mermaid ```` diagrams drawn as pictures (click to enlarge; the
  source is under them), and images: web URLs and local paths (relative ones
  from the chat's folder). Click an image to enlarge it, download it or open
  it in a tab. HTML in a reply is shown as text, never run. Text selects and
  copies like any web page; **Copy** under a message copies all of it.
- **Tool calls** show as one row each (name, summary, running/done/failed);
  click to see the output (diffs and errors colored, **Copy**) and the input.
  Failed calls open by themselves. **Thinking** is folded unless Settings
  says otherwise.
- **Edit a message:** **Edit** under one of your messages (or ↑ in an empty
  message box for the last one) puts it back in the message box; sending
  replaces it and every reply after it, in the app and the saved session.
  **Retry** under the last reply sends the last message again.
- **Attach:** 📎, pasting, or dropping files on the message box uploads them
  to `~/.ene/web-uploads/` and adds `[Attached file: path]` lines; images are
  sent to the model as pictures (a model without vision gets `visionModel`'s
  description) and show as thumbnails in your message.
- **Chats and terminal sessions:** the sidebar's **Chats** are the ones
  started in the app (blue edge), **Terminal sessions** the ones started with
  `ene` in a terminal (green edge); click one to read and continue it. ⟳ at
  the bottom looks through your home folder for older terminal sessions.
  **Open** lists chats that have no session file yet (incognito ones, or a
  first reply still running). Search filters by title and folder.
- **Rename / delete:** ✎ and ✕ on a sidebar row (or click the title in the
  header). **Select** deletes several at once; deleting also removes the
  chat's undo checkpoints. ✕ in the header closes a chat: its agent ends, the
  saved chat stays in the sidebar.
- **Incognito** (🕶, Alt+Shift+N) starts a chat that saves nothing; it is gone
  when closed or when the server stops.
- **Working folder:** new chats start in the default folder (`~/ws/tmp` when
  it exists; Settings > General). The 📁 chip in a new chat's header picks
  another with a folder browser (of the machine ene runs on). A started chat
  keeps its folder.
- **Projects:** **＋ New** under Projects: a name, a folder (created if
  missing) and instructions, saved to `<folder>/.ene/instructions.md` so ene
  follows them there from the terminal too. Chats in the folder are listed
  under the project; **＋** starts one, ⚙ edits or removes the project (its
  folder and chats stay).
- **Model:** the field in the header switches the chat's model; type to
  filter. It offers what your local llama.cpp server serves now
  (`local/<name>`), your aliases (`coder → local/…`), and every model of every
  provider whose key is set (as `/model` lists them).
- **Approvals:** commands that need approval show a card with **Allow once**,
  **Always allow** (for the rest of the chat) and **Deny**; questions from the
  model show their options as buttons, plus a field for your own answer.
- **Background work:** while a chat has background shells or monitors, a
  card above the message box lists them with **Stop** and **Stop all**. When
  one finishes or reports, ene continues on its own (a note says so).
- **Tokens:** beside the context figure, `↑18k ↓240` is what the chat's
  requests read and wrote since it was opened here; hover for the exact
  numbers and how much came from the provider's cache.
- **Composer:** Enter sends, Shift+Enter adds a line. While ene works,
  **Queue** sends a message it reads before its next step and **■ Stop**
  (Ctrl+Shift+Backspace) ends the reply and any command it runs. Slash
  commands such as `/compact`, `/btw` and `/fallback` work. A local model's
  progress reading a long prompt shows as a bar.
- **Notifications:** when a reply is ready, a request failed (the error is in
  the chat) or ene needs approval while the
  tab is hidden (or the chat isn't the one on screen), the browser notifies
  you (it asks for permission on your first message).
- **Keys:** Ctrl+B sidebar, Alt+N new chat, Alt+Shift+N incognito, Ctrl+K
  search, Ctrl+, settings, Esc cancels an edit, a rename or a dialog. Narrow
  windows and phones get the sidebar as an overlay.
- **Settings** (bottom of the sidebar, or Ctrl+,):
  - *General:* default folder, light/dark theme, text size, notifications,
    thinking shown expanded, running scheduled tasks while ene web is not
    running, finding terminal sessions, stopping the server.
  - *Skills:* install from a folder, a `SKILL.md`/`.md` file, a `.zip`/`.skill`
    archive or a git URL into `~/.ene/skills`; open or remove installed ones.
  - *MCP servers:* add a local server (a command line plus `KEY=value`
    environment lines) or a remote one (an `https://` URL plus `Name: value`
    header lines), or remove one. Saved in `~/.ene/settings.json`
    (`mcpServers`), so the terminal uses them too; new chats connect to them.
  - *Tools:* every built-in tool ene has, each with a switch. Switched-off
    tools go to `permissions.deniedTools`, which ene refuses and no longer
    offers to the model.
  - *Scheduled tasks:* a name, a cron schedule (`0 9 * * *`, `*/30 * * * *`,
    `@daily`, presets in the list), a folder and a prompt. ene web runs it in
    a new chat at those times and notifies you; **Run now** runs it at once.
    **Run scheduled tasks while ene --web is not running** installs a
    systemd user timer (`ene-scheduled-tasks.timer`, every minute) that runs
    `ene --run-due-tasks`: due tasks run with `ene prompt` in their folder
    while no app is open, notify you with the start of the answer, and log to
    `~/.ene/scheduled-tasks.log`; a task missed while the computer was off
    runs once at the next tick, not once per missed time. A task whose
    previous run is still going is skipped until that run ends. Turning it off
    removes the timer. Such runs have no one to approve commands, so calls
    that need approval are refused.

Commands run without a terminal, so prompts such as `emerge --ask` cannot be
answered; ene tells the model to use non-interactive flags, and adds a hint
to the output when a command fails that way.

The app keeps its projects, chat titles, preferences and scheduled tasks in
`~/.ene/desktop.json` ; agent errors go to
`~/.ene/desktop-agent.log`.

#### The old desktop window

`ene --web` replaced the iced desktop window, which is no longer built: its
code is kept in `rust/crates/deprecated`. `ene desktop` opens `ene --web`, with
the same projects, titles, preferences and scheduled tasks, and
`scripts/install-ene.sh` removes a window installed earlier.

### Editors (ACP)

`ene acp serve` runs ene as an [Agent Client Protocol](https://agentclientprotocol.com)
agent on stdin/stdout, so an editor that speaks ACP, such as Zed, can use it
as its agent. In Zed's `settings.json`:

```json
"agent_servers": {
  "ene": { "command": "ene", "args": ["acp", "serve"] }
}
```

Each agent thread starts one `ene acp serve` in the folder the editor opens
it for; settings, permissions, sandbox, tools, models and the saved session
are the same as in the terminal. The editor shows the reply and thinking as
they stream, each tool call with its result, and asks you before calls that
need approval (Allow once, Always allow, Deny). Stop in the editor stops the
turn as Esc does. A turn that fails is reported to the editor as an error,
with the reason. Files you attach are passed as paths, or with their text
when the editor sends it; pictures are attached as in the desktop app.
Reopening an earlier thread loads its ene session and shows the
conversation again. MCP servers configured in the editor (stdio and HTTP)
are added to ene's own for that thread; one of ene's with the same name
wins. Slash commands such as `/compact`, `/cost` or `/undo` typed as a
prompt run as in the desktop app.

Not supported yet: modes, `AskUserQuestion` (the model decides and says
so), and the editor's file system and terminals. `ene acp` (without `serve`) prints this status;
`--output-format json` gives it as JSON.

Edits are sent as ACP diffs, which the editor shows in its own diff view.

### VS Code and RSCode

`editors/vscode` is an extension with an ene chat in the side bar. Pack and
install it, naming your editor's command (`code`, `codium`, `rscode`, …):

```bash
scripts/build-vscode-extension.sh --install code
```

Reload the window, open a folder and press **Ctrl+Alt+E** (or click the ene
icon in the activity bar). The panel is the [web app](#web-app-ene---web) in
the editor's colours: the model field, chats, projects, approvals, questions,
attachments and **Settings** (tools, MCP servers, skills, scheduled tasks)
work as described there. New chats start in the open folder. For what has no
button, type the command: `/effort high`, `/permissions read-only`, `/plan`.

The extension starts `ene --web`, or uses the one already running. It stops
the one it started when the editor closes; another window that was using it
starts its own and opens its saved chat again, but a reply that was running
is cut off. To avoid that, keep `ene --web` running in a terminal.

The editor adds:

- The open file or the selected text goes with each message; click its name
  under the message box to leave it out. **Ctrl+Alt+K** mentions it instead,
  and **@** mentions another file.
- **Changed files** lists what ene's edit tools changed in this window: click
  a name for the diff, **Keep** to accept it, **Revert** to put back the file
  as it was before ene's first edit. Files changed by shell commands, and
  earlier changes in a chat opened again, are not listed (`/undo` covers
  those).
- **Fix with ene** is among the quick fixes of an error or warning.
- Links to files in a reply open in the editor.
- The title bar has a new chat, the list of chats, Settings, and ene's full
  terminal interface in the editor's terminal.

Settings: `ene.command` (default `~/.local/bin/ene`, else `ene` from `PATH`)
and `ene.env`, for the server the extension starts. When something does not
start, see **ene: Show Log** in the command palette.

Generic ACP clients work too, but some start the agent through a login shell:
if `~/.bashrc` prints anything there, the connection hangs.

### Full-screen view

Like Claude Code, the interactive REPL draws the whole terminal window: the
conversation fills the top and the input box and status line stay at the
bottom, even while you scroll back. The status line shows the permission
mode and running shells on the left, and the reasoning effort, the model and
the context used on the right; what does not fit the width is left off. The
bottom area grows for a long prompt, the `/` menu (above the input box), an
approval or a question, and shrinks back afterwards.

Reads, searches and commands made one after the other are one line, such as
`Read 2 files, ran 1 shell command · 1 failed`, that grows as they finish;
click it or press Ctrl+O for each call with its output. An edit has a block of
its own with its diff, where the words that changed stand out.
Opened while calls are still coming in, it stays open and grows. The tool that
is running shows over the activity row once it has taken half a second.

| Key | Action |
|---|---|
| Mouse wheel | Scroll the conversation (3 rows a step) |
| PgUp / PgDn | Scroll a page |
| Ctrl+Home | Jump to the start of the conversation |
| Ctrl+End | Jump back to the end (a *Jump to bottom* hint shows while you are scrolled up; clicking it does the same) |
| Click and drag | Select conversation text; it is copied to the clipboard when you let go (*Copied N characters* shows briefly). Dragging past the top or bottom edge scrolls. A click clears the selection |
| Click on a cut-short tool call, result or thinking line | Expand it in place: the whole command or file content the agent wrote, the whole output, the whole reasoning. Click it again to collapse it |
| Ctrl+O | Expand every cut-short item; press again to collapse them all (also works while a reply is running) |
| Click a file name (`src/main.rs`, `main.rs:12`) | Open the file beside the conversation, at that line. ✕, or Esc at an empty prompt, closes it. In a narrow window it opens over the conversation |
| Click a link | Open it in the browser; pointing at it shows the address |
| Click an image | Show it large; Esc closes it |
| Shift + wheel, or a sideways wheel or touchpad swipe | Scroll wide code and tables sideways: they are cut at the edge (`›`) instead of wrapped |
| Click **N shells** in the status line | Watch a background job's output live (see [Background jobs](#9-background-jobs)) |

Tool calls and results longer than a few lines, and the agent's thinking,
are shown cut short with *(ctrl+o to expand)*; the full text stays in memory
for this session's window. Without full-screen mode (`ENE_FULLSCREEN=0`,
`/tui default`) they stay cut short.

While you are scrolled up, new output does not move the view. Selected text
is copied with `wl-copy`, `xclip`, `xsel` or `pbcopy`, or else through the
terminal (OSC 52). Selection covers the conversation, not the input box; for
the terminal's own selection hold **Shift** while dragging. Resizing the window rewraps the conversation. When you leave
ene, the window goes back to what it showed before, with only the
`ene --resume …` line added; resuming shows the conversation again. Set `ENE_FULLSCREEN=0` for the previous inline view
(output in the terminal's own history, input box under the last line).

### Diffs and the diff panel

When the agent edits a file, the edit shows under the tool line the way
Claude Code shows it: `Added 3 lines, removed 1 line`, then the changed lines
with their line numbers, removed lines on red and added lines on green across
the row, syntax-coloured, with a few unchanged lines around them. Long lines
wrap with their `+`/`-` marker; a long diff ends with `… +N more lines`.

In the full-screen view, a **diff panel** on the right shows what is
uncommitted in the working tree (against `HEAD`, new files included; ene's
own `.ene/` files left out): `N files changed +A -R`, one row per file with
its counts, then each file's diff. It updates after every edit and every turn.

| | |
|---|---|
| Mouse wheel over the panel | Scroll the panel (the conversation stays where it is) |
| Click its ✕ | Close it for this session (`/diffpanel` opens it again) |
| Window narrower than 110 columns | A box above the input box says so instead; its ✕ dismisses it |
| `/diffpanel [on\|off]` | Show or hide it; saved (`"diffPanel": "off"` in `~/.ene/settings.json`) |
| `ENE_DIFF_PANEL=0` | Turn it off for one run |

The panel takes two fifths of the window. It appears only when something has
changed.

### Your own keys

`~/.ene/keybindings.json` binds keys in the input box, ahead of the
built-in ones (`/keybindings` creates it and lists the actions):

```json
{ "bindings": {
    "f2": "/focus",
    "ctrl+g": "submit",
    "ctrl+t": "text:TODO: ",
    "ctrl+l": "none"
} }
```

A key (`ctrl+x`, `alt+x`, `shift+up`, `f5`, `pageup`, `enter`, `tab`, `esc`)
maps to an editor action (`submit`, `newline`, `clear-input`, `cancel`,
`history-prev`, `history-next`, `history-search`, `line-start`, `line-end`,
`word-left`, `word-right`, `delete-word`, `delete-to-start`, `delete-to-end`,
`clear-screen`, `cycle-mode`, `complete`), a slash command (what you typed
comes back at the next prompt), `text:` to insert, or `none` to switch a
built-in key off. Changes apply at the next prompt.

## 4. Typing at the prompt

| Key | Action |
|---|---|
| Enter | Send |
| Shift+Enter, Alt+Enter, Ctrl+J, or a trailing `\` | New line |
| Up / Down | Previous / next history entry (in multi-line input, moves between lines first) |
| Tab | Complete a `/command` and its arguments (`/theme`, `/output-style`, `/skills show`, `/mcp show`, folders after `/add-dir` and `/cd`, …) or an `@path` |
| Shift+Up / Shift+Down | More / less reasoning effort (low, medium, high, xhigh, max), shown in the status line; also works while a reply is running, for what you send next. Not when `lockedEffortLevel` is set |
| Ctrl+_ or Ctrl+Z | Undo the last change to the input, a word at a time |
| `/` | Opens the command menu; type to filter, Up/Down to pick, Tab to complete, Enter to run, Esc to hide |
| Esc | Hide the menu; with no menu open, clear the input |
| Ctrl+C | Clear the input. On an empty input: shows *Press Ctrl-C again to exit*; a second press within 2 s exits |
| Ctrl+D | Delete the character under the cursor. On an empty input: press twice to exit |
| Ctrl+L | Clear the screen |
| Ctrl+V | Attach the clipboard's image as `[Image #1]`, or paste clipboard text (on X11 needs `xclip`); also works while a reply is running |
| Ctrl+A / Ctrl+E, Home / End | Start / end of line |
| Ctrl+W, Ctrl/Alt+Backspace | Delete the previous word |
| Ctrl+U / Ctrl+K | Delete to start / end of line |
| Ctrl/Alt+← / → | Move by word |

The input is highlighted as you type (`code`, **bold**, headings, fences,
`/commands`, `@paths`). Pasted text keeps its newlines and never submits on
its own; a large paste collapses to `[Pasted text #1 +40 lines]` and is
expanded when sent. History is saved to `~/.ene/history.jsonl`.

Mention files with `@path` (Tab completes them) so the agent reads them. See
[`docs/navigation-file-context.md`](./docs/navigation-file-context.md).

## 5. While a reply is running

| Key | Action |
|---|---|
| Esc | Stop the reply, and the shell command it is running (that command's process group gets SIGTERM, then SIGKILL after 3 s). Background jobs keep running; stop them with `KillShell`/`TaskStop` or `/tasks` |
| Ctrl+C | Stop the reply (same as Esc; the program keeps running) |
| Typing + Enter | Queue a message. It is passed to the agent before its next step (after the tools it is running, or right after its reply, which then goes on in the same turn), shown as `> text (sent to the agent)` |
| Typing + Ctrl+Enter | Send it now: queue the message (with any already queued) and cut off the reply being written, so the agent reads it at once and goes on in the same turn (`(reply cut off to send your message)`). A tool that is running finishes first. Needs a terminal with the kitty keyboard protocol (kitty, Ghostty, WezTerm, foot); elsewhere Ctrl+Enter is a plain Enter |
| `/` | Opens the same command menu as at the prompt, above the input row: ↑/↓ select, Tab completes, Enter runs the selected command, Esc closes the menu (the reply keeps running) |
| `/command` + Enter | Runs a slash command. Commands that only show something or change the view (`/help`, `/todos`, `/tasks`, `/diff`, `/config`, `/agents`, `/skills`, `/hooks`, `/focus`, `/diffpanel`, `/theme`, `/color`, `/stop`, `/keybindings`, `/version`, `/sandbox`) run at once; the others (`/model`, `/compact`, `/cost`, …) show `(runs when the reply ends)` and run then. Slash commands are never passed to the agent |
| Ctrl+V, or the terminal's paste (Ctrl+Shift+V, middle click) | Paste at the cursor, as at the prompt. Line breaks stay in the text (shown as `↵`) and never send it; Enter does |
| Ctrl+Shift+C | Copy the selected conversation text again (letting go of the mouse already copied it), in a terminal that passes the key on; it does not stop the reply |
| Typing without Enter | Kept and pre-filled at the next prompt |
| Ctrl+O | Expand or collapse every cut-short tool call, result and thinking block (full-screen mode) |
| ↑ (Ctrl+P) | Edit queued messages: every message the agent has not received yet comes back into the input row (one per line, shown as `↵`), in front of what you are typing. Enter queues the edited text again, as one message. Messages already passed to the agent stay sent |
| ←/→, Home/End (Ctrl+A/E), Backspace, Delete (Ctrl+D), Ctrl+U/K | Move the cursor and edit what you are typing, as at the prompt. Down and Ctrl+←/→ do nothing here |
| Shift+Tab | Pick the next permission mode. At the prompt the status line changes in place (your typing stays) and the mode applies to what you send next; during a reply it shows *(after this reply)* and takes effect when the reply ends |

At the bottom of the window, a block shows what is happening, what you are
typing and the status line:

```text
  Running 1 shell command…
  ⎿  $ cargo test

✻ Pondering… (1m 12s · ↓ 2.3k tokens)

────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt    local/qwen3.6 · ctx 6.3k/16k (39%)
```

Above that line is the tool that is running. After the time and tokens come
*thinking* (waiting for the model, or it is reasoning), or a note when the
model went quiet mid-reply: after 20 s it says *silent 45s · the model may be
writing a file*, as local models (Ollama) send a tool call only once it is
complete, so a long file arrives in one piece. A turn ends with how long it
took: `✻ Cooked for 1m 4s · done 10:42 PM`.

The time counts the whole request; tokens are an estimate of what the model
has sent. The input row shows what you are typing and how many messages are
queued (`[2 queued · ↑ to edit]`); their text is listed above it (the first
four) until the agent receives them. When you stop a reply, queued messages go back into the input box
instead of running. A `/btw` question typed during a reply is not passed to
the running task: it is answered at once, beside it, from the conversation as
last sent to the model (no tools), in a [side chat](#side-chat-btw). A `local/` model
served with `--parallel 1` (llama-gpu's default) answers it only once the
running step is done, so ene waits up to 15 minutes for it there (3 for
hosted models); set `auxiliaryModel` to answer side questions elsewhere at
once. ene --web works the
same way: a message sent while the agent works is queued for its next step, and
`/btw <question>` is answered without starting a turn.

Many commands also run at once, beside the reply, instead of waiting for its
end: `/usage`, `/cost`, `/stats`, `/status`, `/files`, `/copy`, `/history`,
`/context`, `/export`, `/session list`, `/memory` (list, review, share, approve,
forget), `/permissions list`, `/sandbox status`, `/help <search>`,
`/changelog`, `/release-notes`, `/mcp list|show`, `/add-dir`, `/doctor`. The
others say `(runs when the reply ends)` and do that. `/usage` and the like
count the running turn's requests so far, and `/usage` estimates the one being
answered. Commands are coloured while you type
them and where they are shown.

### Side chat (`/btw`)

`/btw <question>` asks something beside the conversation: the answer is not
kept in it, and a running reply goes on. In the full-screen view the chat is a
pane to the right of the conversation (on a narrow terminal, or with
`ENE_FULLSCREEN=0`, a box above the input). Follow-up questions know the
earlier ones of the same chat.

| Key | Does |
|---|---|
| Ctrl+X Tab | Move the typing between the chat and the prompt |
| Enter (in the chat) | Ask a follow-up |
| Esc | Back to the prompt |
| Ctrl+X c | Copy the last answer |
| Ctrl+X f | Fork: a new session that goes on with the question and answer |
| Ctrl+X s | Send the question and answer into the conversation |
| Ctrl+X x, the ✕, or `/btw` | Hide the chat; `/btw` shows it again |

With `ENE_FULLSCREEN=0` (inline view), the block follows the reply down
the screen and stays at the bottom once the screen is full; the reply scrolls
into the terminal's history above it, and a line still being written is
shown at the top of the block until it ends.

### When the agent asks you something

When a decision is yours to make, the agent can ask with a picker instead of
guessing. Its recommendation comes first, marked *(Recommended)*, and the
cursor starts on it:

```text
  [Database] Which database should this project use?
  ❯ 1. PostgreSQL (Recommended)
       Robust indexing, ACID, advanced queries
    2. SQLite
       Single file, zero setup
    3. Type something else…
  ↑↓ move · Enter select · 1-9 jump · Esc cancel
```

| Key | Action |
|---|---|
| ↑ / ↓ (or j / k) | Move |
| Enter | Choose the highlighted option |
| 1–9 | Choose that option directly |
| Space | Tick or untick a checkbox (when several answers are allowed, shown as `[ ]`/`[x]`) |
| Last row, *Type something else…* | Write your own answer, then Enter (Esc goes back) |
| Esc | Don't answer; the agent picks a sensible default and says which |

After you answer, the picker is replaced by a one-line `✓ your choice`. In
scripts and other non-interactive runs nobody can answer, so the agent is told
to choose its recommendation and continue.

Ctrl+C never kills the REPL. It stops the running reply, clears the input,
or is ignored. To leave, press Ctrl+C twice at an empty prompt, press Ctrl+D
twice, or run `/exit`.

## 6. Permissions

Every tool needs a permission level; the session runs in one mode:

| Mode | Allows without asking |
|---|---|
| `read-only` | Reading files, searching, read-only shell commands |
| `workspace-write` (default) | The above plus editing files inside the current directory and ordinary shell commands |
| `danger-full-access` | Everything |

Switch with `--permission-mode MODE` or `/permissions MODE`. `--plan` (or
`--dry-run`) starts in `read-only` as a dry run: the model is told to
investigate with read-only tools and reply with the exact commands and file
edits it would make, the risks and how to verify, without attempting them.
`/plan` does the same inside a session. When a call needs
more than the current mode, you are asked:

```text
 Bash command
 Update the package tree

 sudo emerge --sync

 Do you want to proceed?
 ❯ 1. Yes (y)
   2. Yes, for this session: sudo emerge (a)
   3. Yes, always in this project: sudo emerge (p)
   4. Yes to everything from now on (autonomous) (shift+o)
   5. No (n)

 tab to amend · esc to cancel
```

Pick with ↑/↓ and Enter, or press the number or the letter in brackets. For an edit or a new file, the
change is shown as a diff.

- **Yes** (`y`): allow this one call.
- **For this session** (`a`): allow it for the rest of the session. For bash, this covers the
  first two words of each command that needed approval, so approving
  `sudo emerge` does not approve `sudo tee`. A command that destroys or stops
  something (`rm`, `kill`, `git push --force`, …) is covered only as the exact
  same command in the same folder: approving `rm -rf /srv/old` approves no other
  `rm -rf`. When a command only deletes files inside the project folder, the
  choice reads *deletes inside this project folder* and covers every later
  `rm` and `rmdir` there. The project folder itself, all of it by `*`, anything in
  a `.git`, links that lead out, and paths with variables still ask. (`shutdown`, `reboot`, `poweroff` and `halt` have no target, so
  any time or option is covered.) For PowerShell and Monitor it covers the
  same command in the same folder (or the same job or address to watch), not
  the whole tool. **Always allow** in the web app and in editors works the
  same way.
- **Always in this project** (`p`): the same approval, also in later sessions
  started in this folder. It is saved in `~/.ene/project-approvals.json`;
  remove its line there to be asked again. Your `deny` rules still refuse, but
  an `ask` rule does not ask again for what you approved this way. The choice is
  missing when `~/.ene` is inside the folder (ene started in your home folder).
- **Yes to everything** (Shift+O): allow this call and start an autonomous run,
  like `/autonomous` (see *No questions at all* below). Nothing asks any more,
  destructive commands included; full access starts when the turn ends.
- **No** (`n`, Esc): refuse. The model is told and continues.
- **Tab**: refuse, and type what to do instead.
- **Tools that work in many small steps** (`Browser`, `Pty`,
  `TaskUpdate`, `TaskStop`) ask once: their **Yes** reads *Yes, for the rest of
  this session*, and there is no separate choice for the session. A `Pty` call
  that starts a program, or types a command that is itself risky (`sudo`,
  `rm`, …), still asks. So does a call one of your `ask` rules matches. When
  such a call is approved for good (an **always**, e.g. in auto mode), the
  grant covers *that* program — `Pty` keyed by the command it starts or types,
  `ExecuteCode` by the exact script — not every later call of the tool: a
  different program, or a risky line, asks again.
- **No one to answer** (stdin not a terminal and at its end: a script,
  a scheduled task, `< /dev/null`): the call is refused, and the model is
  told nobody can approve it, not to reach the same result another way, and
  to finish what it can and name the command for you to run. The prompt
  itself goes to stderr, so `--output-format json` output stays valid JSON.

When a shell command deletes files, the prompt lists their full paths
(`Deletes /home/you/project/build`), with `cd`, `~`, `..` and links worked
out. A path that depends on a variable is shown as written and marked.

You are always asked, even in `workspace-write`, for:

- bash commands that run as root (`sudo`, `su`, `doas`, `pkexec`, `run0`);
- destructive commands: `rm`, `dd`, `mkfs*`, `kill`, `shutdown`, `git reset
  --hard`, `git push --force`, `git clean -f`, recursive `chmod`/`chown`,
  `emerge --depclean`, and the like. Every part of `a && b`, `a | b` and
  `$(…)` is checked;
- writing files outside the current directory (use `/add-dir PATH` to allow
  another directory).

**No questions at all.** `ene --autonomous`, `/autonomous` in a session, or Shift+O in the approval box gives
full access and answers every permission question with yes: deleting,
`sudo`, overwriting, leaving the sandbox, whatever `bashApproval` and
`autoMode.soft_deny` say. When the model asks you something, it is told to
decide itself; requests for passphrases, and sign-ins and questions of MCP servers,
are declined. Your `deny` rules, `autoMode.hard_deny`, denied tools and hooks still
refuse. `/autonomous off`, Shift+Tab, `/permissions MODE` or closing ene ends
it, and no settings file can turn it on. Nothing brings back what it deletes,
and a web page or file the model reads can mislead it, so use it in a
container or on a project with a backup. (The `autonomous` preset of
`/auto-mode-setup` is milder: it still asks before destructive commands.)

To be asked only about privileged or destructive bash commands, set:

```json
{ "permissions": { "bashApproval": "risky" } }
```

Two values make bash approvals apply in every mode, `danger-full-access` and
`--dangerously-skip-permissions` included:

- `"bashApproval": "sudo-and-destructive"`: commands that run as root
  (`sudo`, `su`, `doas`, `pkexec`, `run0`) and destructive commands ask.
- `"bashApproval": "destructive"`: only destructive commands ask. Running as
  root alone does not, but a destructive command behind `sudo`, `doas`,
  `pkexec` or `su -c` still does (`sudo rm`, `sudo mkfs`, `sudo emerge
  --depclean`).

Combined with `"defaultMode": "danger-full-access"` and
`"sandbox": { "enabled": false }`, everything else (editing files anywhere,
building, installing into your home) runs without asking. With the sandbox
off, a request to run a command outside it needs no separate approval.

Rules in settings can pre-approve or block tools, e.g.
`"permissions": { "allow": ["bash(cargo test:*)"], "deny": ["bash(curl:*)"] }`.
`bash(cmd)` matches exactly that command; a trailing `:*` (`bash(cmd:*)`)
matches any command starting with `cmd` as whole words (in a `deny` or `ask`
rule, also `cmdx`). A bare `*` is not a wildcard:
`bash(cargo test*)` matches only the literal text `cargo test*`.
`deny`/`ask` rules match a command anywhere in a chain. An `allow` rule must
match the whole command, and with a chain every risky command in it
(root, destructive) must also be matched by an allow rule of its own.
Behind a `:*` rule so must every other command, except ones that only show
text (`cd`, `echo`, `grep`, `head`, …), and none may write to a file with `>`:
`bash(git:*)` approves `git log | head`, not `git status; python x.py`.
`bash(shutdown:*)` approves `shutdown -h +5` (and `sync && shutdown now` in
full-access mode), but `shutdown now; rm -rf ~` still asks.

Rules for MCP tools can match one argument: `mcp__github__create_pull_request(repo:acme*)`
matches calls whose `repo` starts with `acme` (`*` is a wildcard here;
`a.b` reaches into an object). `WebFetch(domain:docs.rs)` matches that host and
its subdomains; with `"permissions": {"webFetchAllowRulesSkipAsk": true}` a
fetch an allow rule matches never asks, even when an ask rule matches too.

**Auto mode.** `autoMode.soft_deny` lists calls auto mode blocks but you may
still allow: the prompt says why, and **y** lets that one run (an allow rule
approves it in advance). `autoMode.hard_deny` calls are refused in every mode.
`/auto-mode-setup autonomous` puts destructive commands in `soft_deny`:

```json
{ "autoMode": { "soft_deny": ["bash(git push --force:*)"], "hard_deny": ["bash(mkfs:*)"] } }
```

In the approval box, **Ctrl+X D** refuses the call at once (also while typing
what to do instead) and moves on to the next prompt.

### SSH key passphrases

Commands the agent runs have no terminal, so `ssh` (and `git push`/`pull`
over ssh) cannot prompt on it. In the REPL, ene sets `SSH_ASKPASS` for those
commands to a helper that asks you instead: a `🔑 Enter passphrase for key …`
line appears, typing shows as `•`, Enter sends and Esc cancels. The answer
goes straight to `ssh`; the model never sees it. Host-key `yes/no` questions
use the same line, with the answer visible. If you set `SSH_ASKPASS`
yourself, or a running `ssh-agent` already holds the key, ene leaves ssh
alone. You do not need to give the agent your passphrase.

For an **unattended run**, where there is no one to type at the prompt, set
`ENE_SSH_PASSWORD` on the command itself and ene answers the password
prompt from it, with no socket and no human — the way `sshpass -e` works. For
example `ENE_SSH_PASSWORD='…' ssh user@host …`, or the same in front of
`scp` or a git-over-ssh command. Host-key `yes/no` questions are never
answered from it (pair it with `-o StrictHostKeyChecking=accept-new`). When
the variable is not set, ene falls back to asking you at the 🔑 prompt (and,
with no terminal to ask on, fails the command rather than hanging).

ene asks you a given prompt **once a session**. When the agent is attacking a
box — `ssh` with `-o NumberOfPasswordPrompts=3`, or the same host tried again
and again — it faces one `user@host's password:` you cannot answer. Once you
dismiss it (Enter on an empty line, or Esc), ene remembers that and lets every
later attempt on that same prompt fail at once, so a brute force or exploit
loop keeps moving instead of stopping on you each time. Type a real password
once, though, and ene reuses it for the rest of the session. Host-key `yes/no`
questions are never remembered — each is always asked.

To keep the secret off the command line, the environment and the transcript,
pass a **handle** instead of the password:

- `ENE_SSH_PASSWORD=@cred:NAME` reads the credential from
  `~/.ene/creds/NAME` (a file you keep `0600`; override the directory with
  `ENE_CONFIG_HOME`). This is also where the agent can drop a password it
  recovered, to reuse it for the session without the plaintext ever appearing.
- `ENE_SSH_PASSWORD=@file:PATH` reads it from any file (a dumped-credentials
  file, say).

A missing or unreadable handle fails closed — ene never falls back to using
the handle text as the password. As a safety net, a plaintext secret that does
reach a command (`ENE_SSH_PASSWORD=literal`, `sshpass -p …`, `--password …`)
is masked as `••••••` in the tool line **and in the saved session transcript**;
`@cred:`/`@file:` handles stay visible so you can see which credential ran.

**sudo.** The same bridge answers a `sudo` password prompt: run `sudo -A …`
(sudo only consults an askpass helper with `-A`) and set `ENE_SUDO_PASSWORD`
— a literal, or a `@cred:`/`@file:` handle, exactly like the ssh one. It is a
separate variable so a sudo password is never sent to an ssh prompt or the
other way round. Example: `ENE_SUDO_PASSWORD=@cred:boxpw sudo -A whoami`.

### Rules of Engagement (scope guard)

For authorised security work, you can tell ene which targets are in scope so
an autonomous run cannot stray off them. Drop an `engagement.json` in
`~/.ene/` (or a project `./.ene/`; both are merged):

```json
{ "allow": ["10.49.128.0/24", "*.lab.internal"], "deny": ["10.49.128.1"] }
```

Entries are an IPv4 address, an IPv4 CIDR, an exact hostname, or `*.domain`
(matches the domain and its subdomains). With a file present:

- **`deny`** blocks *every* command that reaches one of those hosts.
- **`allow`** applies only to commands that run a recognised offensive or
  scanning tool (`nmap`, `hydra`, `sqlmap`, `ssh`, …); their targets must be in
  scope. Your own tooling (`git`, `curl`, `pip`) to an out-of-scope host is not
  blocked — only attacks are constrained.

A refused command is not run; ene says why. The same check covers the `Pty`
tool — both the program it launches and what you later type into an interactive
session, so a reverse shell or an `ssh` hop driven through a pty cannot leave
the scope either. With no `engagement.json`, nothing is enforced.

In such a tool's command every word that looks like a hostname counts as a
target, and names are not looked up. If your scope lists only addresses,
`nmap box.example` is refused: add the hostname or `*.domain` to `allow`. A file
name with a dot looks the same, so write it as a path: `-oN ./scan.txt`, not
`-oN scan.txt`.

This is a best-effort **policy** layer, not a kernel boundary: it checks the
targets written out in the command. It does not see targets in shell variables
(`nmap $HOST`) or files (`nmap -iL targets.txt`), IPv6 addresses, bare names inside
a flag (`--url=host.example`) or a comma list, or, unless denied, names without a
dot. For a hard boundary use the sandbox's `isolate_network`, which cuts commands
off from the network altogether.

## 7. Slash commands

Type `/` to browse; `/help` lists them all. The most useful:

**Settings and local integrations**

These commands run inside the live REPL. Existing `--resume` report commands
remain read-only; the new editing operations require a live session.

| Command | What it does |
|---|---|
| `/config` (`/settings`) | The settings screen, with the tabs Status, Config, Usage and Stats (`/status`, `/usage` or `/cost`, and `/stats` open it on theirs). ←/→ or Tab switch tabs, Esc closes. In Config, ↑↓ choose, Space or Enter changes: on/off settings change in place, rows ending in `›` open their own menu and come back; `/` searches. Personal settings go to `~/.ene/settings.json`, those marked "this project" to `.ene/settings.local.json`; a note says when something else overrides the value. In Stats, ↓ moves to its views (Overview, Models, Speed), ↑ back to the tabs, and `r` cycles all time, 7 and 30 days. Ctrl+S copies a tab as text. The mouse works too: click a tab, a view or a row (a second click on a row changes it), or scroll. In the full-screen view it also opens while a reply runs, and closes when ene has to ask you something or the reply ends; rows that open a menu need the reply to end. Without a terminal, and during a reply outside the full-screen view, these commands print their reports as text |
| `/config key=value ...` | Save validated settings to `.ene/settings.local.json` and apply them to this session. `/config --help` lists keys; `/config edit` opens the file in `$VISUAL` or `$EDITOR` |
| `/autonomous [on\|off]` | Run without any question, destructive commands included, until turned off or ene closes |
| `/permissions list` | Show effective permission rules |
| `/permissions add allow\|ask\|deny <rule>` | Add a project-local rule; for example `/permissions add allow Bash(git status)` |
| `/permissions remove allow\|ask\|deny <rule>` | Remove a project-local rule. Rules inherited from other files must be edited in those files; rules across scopes are additive |
| `/memory [list\|on\|off]` | Inspect memories or persist the project's automatic-memory preference. `ENE_AUTO_MEMORY=0` still takes precedence |
| `/memory edit [project\|user\|auto]` | Edit the project's `CLAUDE.md`, the user's Ene `CLAUDE.md`, or the automatic-memory index, then reload instructions |
| `/memory share <name>` | Move a project memory to the shared folder, loaded in every project |
| `/memory review [all]`, `/memory approve <name>` | Memories saved while untrusted content was in the conversation wait here until approved (see [Auto memory](#auto-memory)) |
| `/memory forget <name>` | Delete a memory of this project, a shared one, or one that waits for review, so that `/learn undo` does not bring it back either |
| `/sandbox [status\|on\|off\|toggle]` | Bare `/sandbox` (or `status`) only reports; `on`, `off` or `toggle` change the project's sandbox request. The status report distinguishes requested protection from protection supported and active on this machine |
| `/mcp login <server>`, `/mcp logout <server>` | Sign in to an MCP server in the browser (OAuth), or delete that sign-in. Also `ene mcp login <server>` |
| `/mcp enable\|disable\|reconnect [server\|all]` | Update persistent server enablement or reconnect. Refresh rebuilds all runtime connections and tool discovery |
| `/changelog` (was `/release-notes`) | Display the Ene changelog (`rust/crates/ene-tui/CHANGELOG.md`) bundled into the binary; does not spend model tokens |
| `/terminal-setup` | Install Shift+Enter in VS Code/Cursor terminal keybindings, preserving unrelated entries and creating a backup. Existing files must be strict JSON; JSONC comments or conflicting terminal bindings produce an error without changing the file. Other terminal types still need manual setup |
| `/ide [status\|open [code\|cursor\|zed]]` | Show terminal/workspace information or launch an installed editor on this workspace; no IDE RPC connection is established |
| `/heapdump` | Save a private JSON report of process memory metrics and session counts under `~/.ene/diagnostics`. This Rust process has no JavaScript heap; the report contains neither conversation text nor credentials |
| `/vim [on\|off]` | Toggle and save basic Vim editing. Start in insert mode; Esc enters normal mode; `i/a/I/A` return to insert mode; `h/j/k/l`, `w/b`, `0/$`, and `x` move or delete. Enter submits. While Vim mode is on, Esc no longer clears the input box. Counts, operators, registers, and Vim undo are not implemented |

### Shell sandbox and host commands

On Linux, `sandbox.enabled: true` requires Bubblewrap (`bwrap`) with working
unprivileged user namespaces. Commands run with your user ID and no capabilities.
The host filesystem is mounted read-only; the current workspace is writable.
`filesystemMode: "allow-list"` additionally permits existing paths listed in
`allowedMounts` (relative paths resolve against the workspace). An empty allow-list
is rejected. `filesystemMode: "off"` explicitly permits host filesystem writes
subject to your normal user permissions; namespace isolation remains enabled.
A private `/tmp`, `/dev`, and PID namespace are always created. The private
`/dev` holds only basic devices (null, zero, random, tty, pts, shm), so hardware
such as `/dev/i2c-*`, `/dev/video*` or `/dev/ttyUSB*` is absent inside the
sandbox. When a sandboxed command names such a device, its result ends with a
`[sandbox]` note saying so, so the model does not conclude that the device is
missing on the machine and can ask to rerun the command on the host. Network access is
available unless `networkIsolation: true` is set. `namespaceRestrictions: false`
disables the extra IPC/UTS isolation, not the namespaces needed for enforcement.

As in Claude Code, the sandbox confines **writes**, not reads: commands
inherit ene's environment (API keys, `SSH_AUTH_SOCK`, `DISPLAY`) and can read
your home folder, so ssh, git over ssh, docker and GUI programs work as they
do in your shell. Two things are kept from running outside the sandbox later:
in the workspace, `.git/hooks`, `.git/config`, `.envrc`, `.ene.json` and
`.ene/settings*.json` are read-only, so a command cannot plant something that
runs on your next `git commit`, `git status`, `cd` or ene start. `git add`,
`commit`, `status`, `log` and `push` work; `git config` does not.
`write_file`/`edit_file` run in ene itself, so writing those paths (anything
under `.git`) asks first, in every mode below full access.

For a repository or files you do not trust, set `"sandbox": {"hideSecrets":
true}`. Commands then get a clean environment (`PATH`, `HOME`, `USER`,
`SHELL`, locale, `TERM`, `TZ`; no API keys, `SSH_AUTH_SOCK` or `DISPLAY`)
and do not see `~/.ssh`, `~/.gnupg`, `~/.aws`, `~/.kube`, `~/.docker`,
`~/.config/gh`, `~/.netrc`, `~/.git-credentials`, browser profiles,
keyrings, `~/.ene`, `~/.claude`, your `XDG_RUNTIME_DIR` (session bus,
agents, Wayland) or the docker, podman and system-bus sockets you can
reach. ssh, git over ssh, docker and GUI programs then fail in the sandbox.
`/sandbox` shows whether it is on. Only your own settings, or a project file
you trusted, can turn it on or off.

To keep some paths closed until you say so, list them in
`"sandbox": {"filesystem": {"ask": ["~/.aws", "secrets/", ".env"]}}`
(relative paths are in the workspace). A command that names one asks before it
runs: this time, for the session, or no. One that gets there another way
(a script, a variable) fails with "Permission denied"; the question comes
then, and the model reruns the command if you allow it. Where nobody can
answer (`ene -p`, the desktop app) they stay closed. This covers sandboxed
shell commands: use `permissions` rules for `read_file`, and note that
`excludedCommands` and host commands you approve are outside the sandbox.

When a sandboxed command fails on a write the sandbox refuses (`Read-only file
system`, `Permission denied`, `Operation not permitted`), its result tells the
model so, and the model asks you to rerun it on the host (below). The same goes
for `sudo`, `su`, `doas` and `pkexec`, which cannot gain root in the sandbox:
there sudo reports root's files as owned by uid 65534 and a "no new
privileges" flag, which the model is told comes from the sandbox, not a broken
sudo.
`sandbox.excludedCommands` lists commands that always run on the host, for
example `["docker", "git config", "npm publish"]`: an entry matches a command
that starts with it as whole words, and only when every command in the line
matches (`docker ps` runs on the host, `docker ps; rm -rf ~` does not). A line
that writes to a file with `>`, names its program with a variable (`$X docker`)
or sets a variable that loads other code (`LD_PRELOAD`, `PATH`) stays in the sandbox.
Ordinary Bash permissions still apply to them. Network access stays on unless
`networkIsolation: true`, so `localhost` services remain reachable. Don't
start ene in your home folder: the whole home folder then becomes the
writable workspace. The sandbox covers shell commands only, not other tools or
the Ene process.

`/sandbox` probes the requested setup, including network isolation and mount roots.
If it cannot be enforced, shell execution stops with an error. It never silently
runs the command on the host. Tool arguments may tighten protections but cannot
weaken the configured protections or change the configured mount list.

For necessary host administration, Bash can explicitly request
`dangerouslyDisableSandbox: true`. The approval prompt says **Host command
(outside sandbox)** and shows the entire command. Ordinary Bash approvals, allow
rules, and hook allow decisions do not approve this request. Session approval
covers only that exact host input and working directory. Without approval, the
host command cannot execute, including from unattended/sub-agent calls. This
exception leaves the global sandbox setting enabled. It does not escape a
sandbox imposed on the Ene process by another application, or grant sudo rights;
sudo still requires the host's usual authentication. There is no automatic host
retry when a sandboxed command fails.

Use `emerge -s lockscreen` for package searches; it does not need sudo. Shells run
noninteractively as `sh -c`, using the inherited environment; interactive Bash
aliases such as `em` are not loaded.

Supported `/config` keys are `model`, `theme`, `autoMemoryEnabled`,
`sandbox.enabled`, `sandbox.networkIsolation`, `permissions.defaultMode`, and
`permissions.allow/ask/deny`. Booleans use `true` or `false`; rule lists use JSON
arrays. Assignment values cannot contain whitespace; use `/config edit` for
complex values. Invalid assignments leave the existing file unchanged. Settings
edits preserve unrelated keys; files are replaced atomically with owner-only
permissions on Unix. An unrelated setting edit preserves an explicit session
model or permission mode. Changes can still be overridden by environment
variables. Editor commands require a terminal and temporarily leave the full-screen view.

**Local artifacts and reference prompts**

| Command | What it does |
|---|---|
| `/artifacts [list\|open <file>\|attach <file>]` | List files in `.ene/artifacts`, open one in its default application, or attach a UTF-8 file up to 1 MiB to the conversation. Paths and symlinks must remain inside the artifact directory |
| `/artifact-capabilities [request]` | Explain local artifact formats, opening, and attachment without claiming a hosted artifact API |
| `/artifact-diagramming [request]` | Guide the model in producing accessible SVG diagrams |
| `/design <brief>` | Ask the model to create a self-contained HTML/SVG design in `.ene/artifacts` |
| `/slides <brief>` | Ask the model to create a presentation with available document tools, or a navigable and printable HTML slide deck |
| `/claude-api [task]` | Ask the model to inspect the project's SDK and consult official Anthropic documentation before working on API code |
| `/plugin-authoring [task]` | Ask the model to inspect the actual Ene plugin schema and build and validate a plugin |

The reference and generation commands run a model turn and use its configured
tools and permissions. Designs and slides are local files, not uploads to Claude
Design or Claude Slides. Ene does not provide account sharing, cloud artifact
hosting, or the proprietary dynamic-workflow engine.

**Browser-assisted account commands**

`/upgrade`, `/usage-credits`, and `/privacy-settings` open the corresponding
Claude account page, or print its URL when no browser can launch. Sign-in and
account changes happen in that browser. `/install-github-app` requires a
`github.com` origin and opens the official App installation flow; it does not
create Actions workflows, write secrets, or install the app without browser
confirmation. `/rate-limit-options` lists recovery choices; `usage` and `upgrade`
open the corresponding pages. It does not automatically resume a rate-limited
request or change billing.

**Session**

| Command | What it does |
|---|---|
| `/help [words]` | List commands; with words, only the commands whose name, alias or summary has them all (`/help review stack`) |
| `/status` | The Status tab of the settings screen: version, session, folder, git, model, permission mode, sandbox, MCP servers, settings files in use, memory files; then agent, skill and command files that are broken (not loaded) and why, and features a setting or variable turned off (`disableAllHooks`, `ENE_INLINE_IMAGES=0`, …) |
| `/model [name]` | Switch the model. Without a name it opens a list: the current model, your aliases, and the models of every provider whose key is set (for OpenCode also a signed-in account, for ChatGPT only that), plus the local server's when it is running. A provider without a key is not listed; after removing a key, start ene from a new terminal, since an open one keeps the old variables. Each row shows the provider, context size and whether it's free. Type to filter (every word must match), ↑↓ and Enter to pick, Esc clears the filter, then cancels. Enter on text that matches nothing uses it as the model name. The list fits the terminal height, and the model lists load in the background when ene starts. A switch (from the list or `/model <name>`) is saved as `model` in `~/.ene/settings.json`, so ene starts with it next time |
| `/permissions [mode]` | Show or switch the permission mode |
| `/effort [low\|medium\|high\|xhigh\|max\|default]` | Reasoning effort for models that support it. A model without `xhigh` or `max` gets the highest level it has |
| `/fast [on\|off]` | Quicker replies: low reasoning effort, and the `fastModel` setting's model if you set one; `off` restores both |
| `/clear [--confirm]` | Start a fresh session |
| `/compact` | Summarize old history to free context. Hosted models write the summary themselves (objective, requirements, decisions, work state, files, next steps); local models get the one built from the messages, which costs no request |
| `/fallback [model, …\|off]` | The models to switch to, in order, when the current one fails (rate limit, no credit, server errors, silence). Without an argument, a list like `/model`'s with `off` at the top; type to filter. Saved as `providerFallbacks.fallbacks`; a `local/` fallback starts its model server when needed. Works in `ene --web` too |
| `/btw [question]` | Quick side question, answered from the conversation without tools; neither question nor answer is kept in the conversation or the saved session. A pane beside the conversation, or a box above the input ([side chat](#side-chat-btw)). Without a question, shows or hides it |
| `/recap` | One-line summary of the session (not kept in the conversation) |
| `/goal [--fresh] [condition\|clear]` | Keep working across turns until the condition holds (up to 20 rounds; Esc pauses). The model can answer `GOAL BLOCKED: <reason>` for something only you can fix; blocked twice in a row, the goal pauses instead of using up its rounds. The goal is saved with the session, so it survives a restart or `/resume`. `--fresh` runs each round in a new session that starts with only the goal, the previous round's report and `.ene/goal-progress.md` (kept by the model): for long goals on a small local context window. Earlier rounds stay saved (`/resume`). No argument shows the goal |
| `/loop [interval] <prompt>` (`/proactive`) | With an interval (`30s`, `5m`, `2h`): run the prompt now and again every interval until you press a key. Without one: self-paced; after each run the agent picks when to run again (1 min to 1 h, with ScheduleWakeup) or ends the loop, and the next run starts while the prompt is idle. `/loop stop` cancels the pending run |
| `/autocompact [auto\|<tokens>]` | Show or set the context size that triggers compaction (`150k`, `1m`); saved |
| `/branch [name]` | Fork the conversation here and switch to the fork; `/resume <id>` returns to the original |
| `/cd <path>` | Move the session to another directory; instructions and memory are reloaded |
| `/subtask <task>` | Hand a side task to a background subagent that reports back |
| `/fork [prompt]` | With a prompt, a background subagent works on it with this conversation's context; without one, saves a forked copy you can `/resume` |
| `/advisor [model\|off]` | Let the model consult a second model (through a sub-agent) at key moments |
| `/bug [report]` (`/share`), `/feedback [report]` | Save a report with your setup and this session to `~/.ene/feedback-bundles/` for you to send |
| `/batch <instruction>` | Plan a large change as independent units, then run them as background subagents in git worktrees |
| `/debug [problem]` | Troubleshoot ene itself from its settings, `ene doctor` and this session |
| `/import [codex\|gemini\|cursor] [--dry-run]` | Bring instructions, MCP servers and commands over from other agents |
| `/insights` | HTML report on how you use ene, from your sessions |
| `/team-onboarding` | Onboarding guide for a teammate from this project's sessions |
| `/dataviz [request]` | Chart and dashboard design guidance |
| `/run-skill-generator` | Write a project skill that teaches `/run` and `/verify` to start the app |
| `/context [show\|clear]` | Estimated tokens versus the model's context window, the auto-compaction threshold, and where they go: system prompt, tool definitions (as sent, after deferral), message text, tool calls, tool results, thinking, images |
| `/usage`, `/cost` | The Usage tab of the settings screen: the provider and model in use, how full the context window is and with what, then the session's token usage, estimated cost and cache hit rate, and graphs: the context each model call of this session read (cached or new: a tall column of new tokens is a cache miss), and the tokens of the last 14 days in all projects, per day and per model (the one in use first), from the usage log (below). Costs are the model's real list price from the models.dev catalog; a local model is free, a model in your OpenCode Go plan says so, one ene could not check says "unverified", and a model without a known price says "unknown" |
| The usage log | `~/.ene/usage.jsonl`: one line per model call (time, model, folder, token counts; nothing of the conversation), also for sub-agents, summaries and calls a compaction or `/clear` removed from the session. Past 20 MB the older half goes. Delete it to start over. Days before the log began are filled in from the saved sessions, where a session counts for the last model it used |
| `/mode [direct\|coordinated\|orchestrated\|auto\|off]` | Work alone or with helpers in this session; alone, shows what is in force and why (section 9) |
| `/inspect [session id]` | What a session did: turns and time worked, the model and why that one, requests (and how many came back without token counts), tokens and cost per model, tool calls and how many failed, files edited, checks, retries, switches to another model with the reason, compactions. `/inspect timeline [session id]` lists the events one by one, `/inspect forget [session id]` deletes them. It only reads the event log, so looking at an old session runs nothing |
| The event log | `~/.ene/events/<session>.jsonl`: names, figures, paths of edited files, check commands and error lines, with credentials masked; nothing of the conversation. At most 1 MB a session and the newest 100 sessions; deleted with its session. `"eventLog": false` or `ENE_EVENT_LOG=0` turns it off |
| `/stats` | The Stats tab of the settings screen. Overview: a calendar of the last year, favorite model, totals, active days and streaks. Models: tokens per day, and per model. Both count the usage log and saved sessions of all projects, cached input included. Speed: a table for the last turn: per model request, the context size and how much of it the server had cached, the wait for the first token, the generating time and output tokens/s, and the time the tools took; then session averages. A low cache share means the prompt is re-read every step; a long first-token wait means slow prompt reading |
| `/resume [session]`, `/session` | Load, list, fork or delete saved sessions. `/resume` alone lists this folder's sessions (newest first, by their first request, with age and size) to pick from; type to filter |
| `/rename <name>` | Name the session |
| `/history [count]` | Summary of recent turns |
| `/export [file]` | Save the conversation |
| `/exit` | Quit |

Claude Code's names work too: `/reset` and `/new` (`/clear`), `/quit`
(`/exit`), `/settings` (`/config`), `/continue` (`/resume`), `/checkpoint`
(`/rewind`), `/allowed-tools` (`/permissions`), `/bashes` (`/tasks`),
`/checkup` (`/doctor`), `/code-review` (`/review`). `/plan <task>` turns plan
mode on and starts planning that task.

**Files and changes**

| Command | What it does |
|---|---|
| `/undo [list\|<n>]` | Revert the files changed by the last request; `list` shows the checkpoints, `<n>` (or `--to <n>`) reverts the newest *n* |
| `/rewind [n]` | List checkpoints, or undo the last *n* requests |
| `/diff [--stat\|--name-only\|<repo>]` | Current changes, one section per repository: the one you are in (or each repository directly inside a folder of them) and those of `/add-dir` directories; `/diff <repo>` shows one. On a terminal: totals, one row per file, then highlighted hunks (new files included; plain `git diff` when piped or with `NO_COLOR`). `--stat`: lines added/removed per file; `--name-only`: just the changed and untracked files |
| `/files` | Files read, written or edited in this session |
| `/add-dir <path>` | Let file tools work in another directory without asking |
| `/commit`, `/pr`, `/issue` | Draft a commit, pull request or issue |

**Input helpers**

| Command | What it does |
|---|---|
| `/retry` | Resend the last failed (or last) prompt |
| `/paste` | Send the clipboard as a prompt |
| `/image [path]` | Attach an image file, or the clipboard image, to the next message (or press Ctrl+V) |
| `/copy [last\|all]` | Copy the last reply or the whole transcript |

**Modes and reviews**

| Command | What it does |
|---|---|
| `/plan [on\|off]` | Plan mode: read-only tools, the model replies with a plan. `/plan off` restores your previous permissions |
| `/review [scope]`, `/security-review [scope]`, `/bughunter [scope]` | Ask the model for a review. `/code-review` follows every tracked `REVIEW.md` (a folder's applies to files under it, deeper ones win) |
| `/code-review --stack [scope]` | Review the current branch and each branch it is stacked on, layer by layer down to the default branch |
| `/eval-builder [build [n]\|run]` | Build an eval set for `/code-review` from up to `n` (10) past bug fixes in `.ene/evals/review/cases.jsonl`; `run` replays each buggy change in a throwaway worktree, reviews it blind, and reports recall |
| `/simplify [focus]` | Have the model clean up the changed code (reuse, simpler logic, style) and apply it |
| `/pr-comments [pr]` | Summarize a GitHub PR's comments with `gh` (default: the current branch's PR) |
| `/todos` | Show the model's current todo list. Each change is also logged as a typed event (`task.created`, `task.started`, `task.completed`, `task.reopened`, `task.removed`, with the task and a timestamp) to `.ene-todos.events.jsonl` beside `.ene-todos.json`, for scripts and status tools; `ene init` gitignores both |
| `/run [what]`, `/verify [what]` | Have the model launch the app and drive it / confirm a change works by running it, not only tests |
| `/deep-research <question>` | Web research across sources with a cited report |
| `/update-config <request>` | Describe a settings change; the model edits the right settings file |
| `/fewer-permission-prompts` | Find often-approved read-only commands in past sessions and propose allow rules |
| `/output-style [style]` | List or switch output styles: `default`, `explanatory`, `learning`, `concise`, or your own in `.claude/output-styles/` / `.ene/output-styles/` (Claude Code's format); saved |
| `/tui [fullscreen\|default]` | Switch between the full-screen and inline views now; saved |
| `/scroll-speed [rows]` | Rows one mouse-wheel step scrolls (1-20); saved |
| `/color [color\|default]` | Input box color for this session: red, blue, green (default), yellow, purple, orange, pink, cyan; no argument picks one |
| `/statusline [description]` | Have the model write a status line script; ene runs the `statusLine.command` setting before each prompt with session JSON on stdin and shows its first line under the input box |
| `/terminal-setup` | Check whether Shift+Enter works in this terminal, with setup steps for ones that need it |
| `/reload-skills`, `/reload-plugins` | Re-scan skills; reload plugins, MCP servers and instructions |
| `/skill-doctor` | Each skill's size and how often it was used here |
| `/powerup` | A quick tour of ene features |
| `/keybindings` | Create or show `~/.ene/keybindings.json` (see below) |
| `/diffpanel [on\|off]` | Diff panel (full-screen only): uncommitted changes right of the conversation; see [Diffs and the diff panel](#diffs-and-the-diff-panel). Saved |
| `/focus [on\|off]` | Focus view (full-screen only): your last prompt, one line per tool call with ✓/✗ and +/− lines for edits, and the final reply. The full conversation is kept; `/focus` again shows it. Saved |
| `/background [prompt]` (`/bg`) | Move this conversation to a background ene process that keeps working (on the prompt, or else on the current task) and start fresh here. It cannot ask for permission, so actions that would ask are denied. A notice shows when it finishes |
| `/server:prompt [args]` | Run a prompt an MCP server offers (its skills). Args are `key=value` pairs or text for the first argument. Tab completes them; the model loads them with the Skill tool as `server:prompt` |
| `/plugin builtin` | The plugins that ship with ene |
| `/list-agents` (`/peers`) | Background sessions with their status, plus background shells |
| `/stop [id]` | Stop a background session (or background shell); without an id, the only running one |
| `/summary` | Summary of the conversation |
| `/ultraplan <task>` | Plan before coding: parallel explorer sub-agents, then a plan in `.ene/plans/<task>.md` (approach, steps, risks, verification, rollback). Nothing else is changed; the agent asks before carrying it out |
| `/ultrareview [PR#\|branch\|path]` | Review with four parallel sub-agents (correctness, security, performance, tests); findings are checked and shown as a list (ReportFindings). Changes nothing |
| `/autofix-pr [PR#\|prompt]` | Fix a pull request's failing checks with `gh`: read the failed logs, fix, rerun locally, commit; asks before pushing |

**Environment**

| Command | What it does |
|---|---|
| `/learn [now\|undo\|pin <skill>\|unpin <skill>\|on\|off]` | What the learning loop saved (learned skills with their use, recent changes); `now` reviews the conversation at once, `undo` reverts the last review or curator pass, `pin` keeps a skill from being archived (see [Learning loop](#learning-loop)) |
| `/tasks [list\|view [id]\|get <id>\|stop <id>]` | Everything that runs on without you: background shell jobs, sub-agents, scheduled tasks, the `/loop` wake-up (`wakeup`) and the active goal (`goal`). `stop <id>` (or `x <id>`) stops any one of them, leaving the others running; `view` watches a job's output live |
| `/theme [name]` | `dark`, `light`, `solarized-dark`, `solarized-light`, `tokyo-night`, `none`; saved for next time |
| `/workflows [list\|view <id>\|run <name> [args]\|stop <id>\|resume <id>\|save <id> <name>]` | Workflows (below). Without an argument: a live view beside the conversation, with Stop and Resume buttons |
| `/pane [list\|<name>\|close\|refresh]` | Panes that plugins add (below) |
| `/voice [on\|off]` | Dictate into the input box: hold Space and speak, or tap it to start and again (or Enter) to finish; Esc cancels. Space starts it only at the start of a word, and only at the idle prompt. Needs `pw-record`, `parecord` or `arecord`, and speech recognition: `ENE_WHISPER_MODEL` or `ENE_STT_API_URL`. The recording goes nowhere else and is deleted afterwards |
| `/config`, `/memory`, `/hooks`, `/mcp`, `/agents`, `/skills`, `/plugin` | Inspect configuration and extensions |
| `/plugins install [--yes] <path, git URL or github:owner/repo>`, `ene plugins install` | A plugin's manifest may list `dependencies` (plugins it needs: without them it is not loaded and `/plugin list` says why) and `optionalDependencies` (used when present). Shows what the plugin will run on this machine (hooks, lifecycle commands, tools; outside the sandbox) and asks first. Without a terminal it installs only with `--yes`. `plugins.allow` and `plugins.installPolicy` in settings can limit or block installs |
| `/doctor`, `/sandbox`, `/version`, `/providers`, `/setup` | Diagnostics and provider setup |
| Any command without its argument | Opens a menu instead of printing usage: `/effort`, `/permissions`, `/theme`, `/output-style`, `/color`, `/tui`, `/scroll-speed`, `/autocompact`, `/advisor`, `/auto-mode-setup`, `/sandbox`, `/memory`, `/mcp` and `/plugins` (turn on and off, reconnect, details), `/skills`, `/agents`, `/session` (resume, fork, delete), `/rewind`, `/tasks`, `/stop`, `/clear` and `/help` (search every command and run it). ↑↓ and Enter choose, 1-9 jump, long lists filter as you type, Esc leaves without changing anything. The typed forms (`/effort high`, `/mcp list`) work as before |
| `/login`, `/logout` | Set up a provider, sign-in and model (the setup wizard) and switch to it at once, or remove the saved ones from `~/.ene/settings.json`. ChatGPT uses your Plus or Pro plan after a sign-in in the browser, without an API key; OpenCode offers a browser sign-in with your Console account besides an API key (see `PROVIDERS.md`); `/logout` forgets these, asking which to remove when there are several. Providers: Anthropic, OpenAI, ChatGPT, OpenCode (Zen and Go), Z.ai, OpenRouter, DeepSeek, Gemini, Groq, Mistral, NVIDIA, xAI, DashScope, your `customProviders`, and local or custom OpenAI-compatible servers; the model list is fetched from the provider. Pick with ↑↓ and Enter (1-9 jump; long lists filter as you type; "Type something else", or the full name in a filtered list, for an unlisted model); Enter on an empty answer keeps the current value; Esc cancels at any step and saves nothing ene also opens without a key for the default model, so you can run `/login` (or `/model`) from there |
| `/auto-mode-setup [careful\|balanced\|autonomous]` | How much runs without asking. `careful`: every shell command asks. `balanced`: only risky ones ask, and common read-only and build/test commands are allowed. `autonomous`: full access, risky commands ask, destructive ones (force push, `rm -rf /`, `sudo`, …) are denied. Written to `.ene/settings.local.json` |
| `/schedule [list\|add <cron> <prompt>\|remove <id>\|run <id>]` | Routines on this machine: an entry in your crontab runs `ene -p "<prompt>"` in this directory on the schedule (`"0 9 * * 1-5"`, `@daily`), with workspace-write permissions, logging to `~/.ene/schedules/<id>.log`. `run` starts one now |
| `/init` | Create a starter `CLAUDE.md` for the repository |

## 8. Undo and checkpoints

Each request that changes files is recorded as a before/after snapshot in a
private git repository under `~/.ene/checkpoints/`. It never touches your
project's own `.git`. This covers edits made by any tool, including shell
commands. Checkpoints survive restarts.

```text
/rewind        # pick a checkpoint to go back to (same as /undo list)
/undo          # revert the last request's file changes
/rewind 3      # revert the last three requests (same as /undo 3)
```

Undo restores the working tree's files only; your git index and commits
are left as they are.

Snapshots are skipped in your home directory, at `/`, in very large folders,
when git is not installed, or with `ENE_SNAPSHOTS=0`.

After a crash or power cut ene repairs that repository by itself at the next
request; older checkpoints stay usable where their data survived. One that is
beyond repair is kept as `<hash>.broken` and a new one is started. Sessions
open in the same project take turns. If a checkpoint cannot be made, ene says
so, and `/undo` says that request has none.

Snapshots older than 30 days are dropped, except the newest 200 of each
project. When a project's folder is gone and its checkpoints were not used
for 30 days, they are removed altogether; projects under `/mnt`, `/media` or
another mount folder are left alone, as the drive may only be disconnected.

Checkpoints and auto memory move with a renamed project, as its sessions do:
ene finds the old path in the sessions saved in the project's `.ene/sessions`,
so this needs at least one saved session there.

## 9. Background jobs

The agent can start long-running commands (dev servers, watchers, long
builds) in the background and keep working. You manage them with:

> **Safety ceiling.** A *foreground* command that sets no timeout of its own
> is stopped once it has produced **no output for `ENE_BASH_MAX_SECS`
> seconds** (default 600), so a process that wedges — a scan or brute force
> stalled on an unresponsive target, a server left running in the foreground —
> can't hang the turn for ever. It is progress-aware: a command that keeps
> printing is never cut off, however long it runs; only a silent, unfinished
> one trips it. When it does, ene tells the agent to re-run with a background
> job or an explicit timeout. An explicit `timeout` stays a hard wall-clock
> limit. Set `ENE_BASH_MAX_SECS=0` to remove the ceiling, or a larger value to
> tolerate longer silences.
>
> **Quiet commands move to the background.** Before that, after 120 seconds
> with no output, such a command goes on as a background job: the agent gets
> what it printed so far and the job's id, can do other work, wait for it or
> stop it, and is told when it exits. `ENE_BASH_BACKGROUND_SECS` changes the
> time; `0` turns it off, and then only the ceiling above applies.

```text
/tasks            # list jobs and their state
/tasks view bg2   # watch bg2's output live (no id: the running one)
/tasks get bg2    # print its output not read yet
/tasks stop bg2   # stop it
```

In full-screen mode, click **N shells** in the status line (shown while
jobs run), or the *Started background job bg2* line under the agent's Bash
call, to watch a job's output live in place of the conversation, like
Claude Code's background tasks. The bottom row shows whether it is still
running. ←/→ switch between jobs, PgUp/PgDn and the wheel scroll back, the
**stop** button ends it, and Esc or ✕ goes back to the conversation (Esc
closes the view first, even during a reply). Watching does not take the
output away from the agent's `BashOutput` reads.

When a job finishes on its own, the agent is told at once, even when the
prompt is idle. All jobs are stopped when you exit.

A plain shell command that leaves a program running with `&`
(`./server &`) no longer blocks the turn: ene returns once the shell
exits, waits a second for the rest of the output, and tells the agent the
program is still running and holds the output open.

The agent can also **monitor** a command (the Monitor tool): each batch of
new output lines (a log line, a test result) reaches it as soon as it
appears, and it can react while you are idle. Monitors stop after their
timeout (5 minutes by default, at most an hour), when the command exits, or
when they print more than 600 lines a minute. `/tasks stop <id>` stops one
early. Besides a command, a monitor can watch:

- a shell already running in the background (`task_id`, e.g. a build started
  with `run_in_background`): its new output arrives as notices, without
  restarting it or polling with BashOutput. When the watching stops (timeout
  or flood), the shell keeps running;
- a WebSocket (`websocket_url`, plain `ws://host:port/path`, with an optional
  first message such as a subscription): each message is an event. For
  `wss://`, the agent runs `websocat` as the command instead.

**Scheduled prompts.** The agent can schedule a prompt in this session with
a cron expression (the CronCreate tool, e.g. `*/10 * * * *`, local time),
once or recurring. A due prompt runs as a turn when the session is idle;
CronList and CronDelete manage them. They outlive the session: they are kept in
`~/.ene/scheduled/`, and the next interactive session you start in that folder
takes them over and says so (one that came due meanwhile runs once then). For
schedules that run without ene open, use `/schedule`.

**Messages between sessions.** Interactive ene sessions running at the same
time can message each other: ListAgents shows the others with their folder and
name (`/rename`), and SendMessage reaches one by id or name ("tell the session
in ../api that the schema changed"). The other agent sees the message at its
next step, or at once when idle, marked as another session's: it is told that
it is not you and approves nothing. You are shown who wrote and the first
lines. At most 20 messages an hour go to one
session, so two agents cannot keep each other busy.

**Workflows.** For work that needs many agents in steps, ask for a workflow
("review every module with a workflow, then verify each finding"). The model
writes a Python script and runs it with the Workflow tool, which asks first
and shows the script. It runs in the background, up to 6 agents at a time (500
in all), while you go on; the result arrives as a notice. In the script:

```python
phase("Review")
found = parallel([lambda f=f: agent(f"Review {f} for bugs", label=f) for f in args])
phase("Verify")
checked = pipeline(found, lambda r: agent("Try to refute: " + r, schema={"type": "object", "required": ["real"]}))
log(len(checked), "checked")
print(checked)          # the workflow's result
```

`/workflows` watches it. A run that you stopped, that failed, or whose ene was
closed continues with `/workflows resume <id>`: agents that finished are not
run again. Runs are in `~/.ene/workflow-runs/<id>/`. `/workflows save <id>
<name>` keeps the script as `~/.ene/workflows/<name>.py`; a project can have
its own in `.ene/workflows/`. The script is sandboxed like a shell command.

**Panes and buttons from plugins (mods).** A plugin's `plugin.json` can add
panes beside the conversation, besides tools and hooks:

```json
{ "name": "ci", "version": "1.0.0", "description": "Build status",
  "panes": [{ "name": "ci", "title": "CI", "command": "./status.sh",
    "refreshSeconds": 30, "open": true,
    "buttons": [
      { "label": "Fix it", "key": "f6", "prompt": "Fix the failing build" },
      { "label": "Rerun", "command": "./rerun.sh" } ] }] }
```

The pane shows what `command` prints (colours too; `COLUMNS` is its width),
again every `refreshSeconds` and after each turn. A button sends a `prompt`
(a message or a slash command) or runs a `command`; `key` presses it from the
input box, unless you bound that key yourself. The commands run in the
working directory, outside the sandbox: installing the plugin lists them all.
The model does not see a pane. Panes need the full-screen view and a window
wide enough; otherwise `/pane <name>` prints it once.

**Signing in to MCP servers.** A server that needs an account (Notion, Linear,
Sentry, …) is configured with its URL only. `/mcp login <server>` opens your
browser and connects the server once you are signed in; when a call meets a
missing sign-in while you are there, ene starts this itself, and asks for a
token only if the server has no browser sign-in. The tokens are in
`~/.ene/credentials.json` (readable by you only), are refreshed by themselves
and are sent to that server's address alone. Addresses must be https (or this
machine). If a server does not let programs register, create an OAuth client on
its site and set `oauth.clientId` and `oauth.callbackPort` (the redirect
address is `http://localhost:<port>/callback`). Without a terminal, ene does not
wait for a sign-in: the call fails and says how to sign in.

**Questions from MCP servers.** A server can ask you for input in the middle
of a tool call (elicitation): values to fill in, or a page to open. ene names
the server and shows its question, and you answer or decline; the time you
take does not count against the tool's time limit. Without a terminal such
questions are cancelled. Do not give a server passwords this way.

**Code intelligence.** The LSP tool talks to a real language server:
definitions, references, hover, symbols, call hierarchies and diagnostics.
It uses the first one installed of rust-analyzer, pyright (or basedpyright,
pylsp), typescript-language-server, gopls, clangd, jdtls,
lua-language-server, solargraph (or ruby-lsp) and zls. Add others by file
extension in settings:

```json
{ "lspServers": { "ex": { "command": "elixir-ls", "args": [] } } }
```

**Worktrees.** EnterWorktree creates `.ene/worktrees/<name>` on a new branch
`ene/<name>` and moves the session there; ExitWorktree returns, keeping or
removing it. When ene exits still inside a worktree it created, it removes
the worktree and its branch if nothing changed there (no edits, no commits);
one with work in it stays, and ene prints where.


### Asynchronous engine

Every turn runs on the [Infinity](https://github.com/hydro-project/infinity)
runtime: interactive REPL turns, one-shot prompts (`ene -p "…"`,
`ene prompt …`), sub-agents and the desktop app's chats. On the engine:

- **Nothing waits on a slow tool.** `bash`, web fetches and sub-agents run in
  the background, and the agent picks up their results as they arrive.
  Reads, searches and edits still answer at once.
- **Parallel calls.** Several tool calls in one reply all run; read-only
  ones run at the same time.
- **Threads.** The model can split work with `spawn_thread`. Each child
  runs concurrently, inherits the conversation so far (or starts empty with
  `fresh_context`), and reports back with `report_to_parent` or
  `close_thread`. Child output is shown on stderr as `[#1] …`.

```sh
ene --permission-mode workspace-write -p "review src/ in parallel, one thread per module"
```

**Parallel limit.** At most `agents.maxParallel` sub-agents run at once across
the whole process — workflow, background, foreground and `ExecuteCode` agents
share the one limit (default 6, range 1–64). Set it in `~/.ene/settings.json`:
`"agents": { "maxParallel": 8 }`. Extra agents wait in a queue rather than
failing, and stopping a queued one removes it from the queue. A project or
local `settings.json` may lower your value but never raise it, so a cloned
repo cannot spend more of your quota. `/workflows` and `/tasks` show how many
agents are running and how many are queued.

**Alone or with helpers (`/mode`).** Unless you set a mode, the model starts
sub-agents as it sees fit. `/mode` sets one for the session, the `execution`
setting for every session, `ENE_EXECUTION_MODE` for one run:

| Mode | Helpers |
|---|---|
| `direct` | None: `Agent`, `Workflow` and `ExternalAgent` are not offered, and running helpers are stopped |
| `coordinated` | One at a time |
| `orchestrated` | Up to `maxConcurrentWorkers` at a time; more wait |
| `auto` | Starts alone. After each reply fixed rules look at sixteen numbers (calls, failures, files, open parts of the task list, …); advice given twice in a row changes the level by one. Without parts that can be handed on, it stays alone, however often a build fails. No model is asked for this |

In a mode, helpers only read unless `workerWrites` is on and they have a
worktree (`isolation: "worktree"`), use the session's provider, start none of
their own, and share limits: 6 per message of yours, 16 tool calls and 180
seconds each, 200,000 tokens together (not counting what the provider read
from its cache). At the token limit, running helpers are stopped; a reply
already on its way can go past it. The task list may give its parts an id,
the parts that come first and the paths that are theirs; each part is given
out once. The engine's own threads (`spawn_thread`) know none of these limits
and are not offered in a mode; `ExternalAgent` needs `crossProviderWorkers` and
`workerWrites`.

`/mode` alone shows what is in force, what the rules advise and why. It also
shows what a small built-in network would have advised. That is only
observed, never followed. `/mode off` goes back to the setting, `/agents
stop` stops all running sub-agents.

**Shared findings.** On a security engagement, agents record findings with
`RecordFinding`/`UpdateFinding`/`ListFindings`/`GetFinding`. They live in
`<project>/.ene/findings.json` (only you can read it), shared across every
agent of the project and kept over compaction, resume and restarts — one entry
per (target, risk). A `confirmed` finding needs evidence that is a file inside
the project or saved command output; a `ruled_out` one must name the control
that blocks it. ene sets the id, the agent and the timestamps, warns if you
paste something that looks like a secret, and treats a finding's text as
untrusted data from the target (the Verification sub-agent sees only the target
and the steps, never the claim). A finding may carry a `CVSS:3.1` vector, which
ene validates and scores (storing the vector, score and severity). View, clear
or export them with `/findings [list|view <id>|clear|export [path]]`; `export`
writes a SARIF 2.1.0 report (GitHub code-scanning / ASPM), with CVSS driving the
`security-severity`.

**In the REPL**, a turn looks as usual, with a few differences:

- Child threads' replies and tool calls are labelled `[#1]`, `[#2]`, and
  the turn's end line counts the threads.
- Text you type and send with Enter while a turn runs goes straight to the
  agent, and interrupts a reply that is streaming.
- Esc or Ctrl+C stops the turn and keeps what it did. Shell commands,
  sub-agents, downloads, MCP tool calls (the MCP server restarts),
  Diagnostics, REPL, CodeSearch, web fetches and searches, and image or
  speech generation stop with it.
- An `Agent` sub-agent whose context fills up compacts its own
  conversation and goes on, as the main turn does.
- Permission prompts, hooks, checkpoints (`/undo`), `--resume` and
  learning work as usual: the session is still ene's own, and each turn
  starts from it and saves what it added.

**With `-p`** (and `--compact`), the JSON output has the usual fields
(message, tool uses and results, iterations, usage, cost), and the run is
saved as a session.

**Sub-agents** (`Agent`) run on the engine too, each on its own, limited to
its type's tools and stopped after 32 model replies, and they use the same
`providerFallbacks` chain as the session. `/btw` side answers also run on
the engine, without tools and without touching the conversation.

MCP tools, images from tools (screenshots), `@image` / `/image`
attachments, `/effort`, the fallback chain and a local server's thinking
budget (`ENE_THINKING_BUDGET`) apply to every turn.

**Turn guards.** Each turn watches what the model does, mostly for small
local models:

- A call that keeps returning the same result is no longer run, and a
  model that keeps sending it anyway ends the turn with a note.
- A call that keeps failing gets a note to change approach, then is no
  longer run; a broad filesystem search (`find /`) gets one warning.
- A reply cut off at the output limit, or one that stops with nothing but
  thinking, is continued (3 times in a row at most, then the turn ends with
  "the model kept thinking without answering…"); a tool call cut off
  mid-input is not run, and the model is asked to send less per call (also
  3 times in a row at most).
- A reply stuck repeating itself is stopped and its text not sent back.
  Thinking or text that loops is stopped while it streams, once the loop
  reaches about 16k characters, rather than running to the output limit.
- Tool calls a local server's parser missed, left in the reply text, are
  run (`ENE_TEXT_TOOL_CALLS=0` turns that off).
- A turn that edited code and is about to end without running anything is
  reminded once to check it (`verifyOnStop`).
- Edits that only switch a file between versions it already had this turn get
  a note to change the approach, then to make a new plan from what failed;
  the fifth in a row ends the turn (`loopLimits`).
- A read of lines the conversation already holds gets a short note
  instead; injected instructions in web or MCP output get a warning; a
  directory's `AGENTS.md` comes with the first call that works there;
  background jobs that finished are reported with the next tool result.
- An empty reply is asked for once more.

The desktop app's chats run on the engine too. Messages sent while ene
works reach the running turn, Stop ends it, and a call you decline still
shows its result. Child threads' replies appear as `[#n]` notices.

Limitations for now:

- Child threads last for one turn: they finish (or are stopped) before the
  turn ends. While they run, the status line shows `N threads`.
- A long turn that fills the context is paused between two steps, the
  session is compacted ("context full: compacted the conversation, going
  on"), and the turn goes on with your request.

Recovered as the classic loop did:

- A model that sends nothing for 60 s (900 s for `local/` models, which
  read the whole prompt first) is asked again once; a second silence in a
  row ends the reply. `ENE_STALL_TIMEOUT_SECS` sets the wait (`0` turns it
  off, leaving only `ENE_API_REQUEST_TIMEOUT`). A reply that has begun may
  pause for 300 s (or that setting, if longer) before the same happens.
- With `-p --output-format json` or `stream-json`, a step that takes longer
  than a minute is named on stderr every minute (`ene: 60s: the model is
  thinking (5120 characters so far)`, `ene: 120s: running bash`).
- A conversation that no longer fits the context window is compacted
  harder than usual and the turn is run again, once (see *A request doesn't
  fit the model's context window* in Troubleshooting).
- A 402 that names the reply size the account can afford is sent again
  with that size (90% of it), which later turns keep.
- A text-only model gets each image as `visionModel`'s description of it,
  or a note when none is set; a model that refuses an image gets them as
  text from then on.
- Hooks print `[hook …]` lines as they start and end.
- Esc stops `Agent` sub-agents and downloads with the turn, as it does
  shell commands.

The design and the plan for the remaining work are in
[`docs/infinity-engine.md`](docs/infinity-engine.md).

## 10. Documents and images

The file tools read `.docx`, `.pptx`, `.xlsx`/`.xls`/`.ods`, `.pdf` and
`.ipynb` as text, so you can ask about them directly. The agent can also
create Word documents (from markdown) and PowerPoint decks, and edit Excel
workbooks in place.

The agent can look at images itself: `read_file` on a PNG, JPEG, GIF, WebP
or BMP (and the `vision_analyze` tool, which also takes a URL) attaches the
picture to the tool result, so "what does ~/Pictures/bug.png show?" works.

Attach screenshots or photos with `/image path.png` or `/image` (clipboard),
or just press **Ctrl+V** at the prompt: a clipboard image becomes an
`[Image #1]` token where the cursor is, and clipboard text is pasted. Pasting
or dropping an image file's path does the same (not in a `!command` or
`/command` line). In kitty and Ghostty (full-screen view) the image pops
up in a frame at the lower right while the cursor is on its token, and a sent
message shows its images below it, each framed under `⎿ [Image #1]`. Backspace removes a token, and its
image is then not sent. Ctrl+V and the popup also work while a reply is running; a message
with an image waits for the reply to end. Large images, however they
get there (tools and the web app too), are made smaller, and a damaged one is
left out with a message.
On Wayland the clipboard is read with `wl-paste` when it is installed, else
directly, so this also works in a distrobox/toolbox container that shares the
host's Wayland socket. X11 needs `xclip`. When nothing can be pasted, ene says
why under the prompt.
Images stay in the conversation: the model sees them in later turns too, and
after `--resume` or `/resume`, which show the conversation again with its
images. They are kept next to the session, in `<session>.jsonl.images/`, and
are deleted with it.
PNG, JPEG, GIF and WebP are supported; the model must accept images (the
local `qwen4-35b-a3b-uncensored` does, through its `mmproj` vision file).

In kitty and Ghostty, images in replies (`![alt](url)`: web URLs, local
paths, PNG/JPEG/GIF/WebP/SVG) are drawn in the terminal, in the full-screen
and the inline view, up to 80 columns by 24 rows. SVG is drawn on white. The
model is told it can show pictures this way. Elsewhere, and inside tmux, the
reply shows `[image:url]`. `ENE_INLINE_IMAGES=0` turns this off, `=1` forces
it on.

Images that tools produce are drawn the same way, under the tool line: a
`read_file` of a picture, `vision_analyze`, `image_generate`, and Browser
screenshots (up to 4 per result). The same switch controls them.

Mermaid diagrams: a ```` ```mermaid ```` block in a reply (flowchart,
sequence, class, state, ER, gantt, pie and more) is drawn as a picture. In
the terminal the block's source is printed as usual and the diagram follows
once the block closes: as an image where inline images work (kitty, Ghostty),
as Unicode box-drawing text elsewhere. The desktop app shows the diagram in
place of the source (**Copy source** copies it), in the app's light or dark
theme; source that does not parse yet, as mid-stream, stays a code block.
Rendering is built in (no browser or `mmdc`). `ENE_MERMAID=0` turns it off
in the terminal, `=text` always draws text.

The **Download** tool saves a file for you: ask "download that image" or
"save the PDF you found", and the agent fetches the URL (or copies a local
file) into `~/Downloads` (`$XDG_DOWNLOAD_DIR` when set), or wherever you say.
It never overwrites: a second `logo.png` becomes `logo (1).png`. Like
WebFetch, it asks for approval unless the permission mode allows it.

### Web pages (Browser)

The **Browser** tool drives a Chrome window through the DevTools protocol:
open pages, list numbered links, buttons and fields, click and type into
them, read the page text, run JavaScript and take page screenshots. It works
on page elements, so it is faster and more reliable than clicking at screen coordinates. ene
runs its own Chrome with the profile `~/.ene/browser` (Chrome refuses
remote control of your everyday profile); logins made there are kept.
`ENE_BROWSER_PORT` (default 9222), `ENE_BROWSER` and
`ENE_BROWSER_PROFILE` change the port, program and profile.

### More agent tools

Besides reading, editing, shell and web tools, the agent has:

- **CodeSearch:** search the code by what you mean ("where are permissions
  checked"): a symbol index of functions, types and modules (cached in
  `~/.ene/index/`, updated as files change), ranked text search and file
  names.
- **Pty:** interactive programs in a terminal: Python or Node REPLs, `gdb`,
  `ssh`, installers that ask questions, TUIs. The agent starts one, types
  into it, presses keys (Ctrl+C, arrows) and reads what it shows.
- **Checkpoint:** the agent can save a snapshot before a risky batch of edits
  and restore it (restoring first saves the current state, so it can be
  undone too). Same private snapshot store as `/undo`.
- **Diagnostics:** runs the project's type checkers, linters and formatters
  (cargo check/clippy/fmt, pyright/mypy, ruff/black, tsc/eslint/prettier,
  go vet/gofmt, shellcheck, clang-tidy) and reads their findings. The `LSP`
  tool gives one file's language-server diagnostics.
- **RepoSignals:** reads the repository before changes: load-bearing files
  (imported by many), contested ones (many recent commits), failing ones
  (named by the last failing check), well-tested ones (an `lcov.info`
  report) and cleanup candidates; or one file in detail before editing it.
- **Trail:** agents working on the same repository (sub-agents, parallel
  chats, worktrees) leave fading notes on paths ("claim: I'm editing this",
  "danger: fragile", "info: …") and sense each other's before touching a
  file. Kept in `~/.ene/trails/`; notes halve in strength every 30-60
  minutes and disappear.
- **GoogleDork:** searches with operators (`site:`, `filetype:`, `intitle:`,
  `inurl:`, exact phrases, exclusions, dates) and gives a Google link for the
  same query.
- **HawkScan:** StackHawk's DAST scanner, as the HawkScan plugin gives it to
  Claude Code: ask for a security scan of a running app or API. `status`
  says what is missing (the `hawk` CLI, or else docker/podman with the
  `stackhawk/hawkscan` image; an API key in `HAWK_API_KEY` or from
  `hawk init --browser`; a `stackhawk.yml`). `guide` serves the HawkScan
  playbook and its references from the Claude Code plugin or
  `~/.ene/skills/hawkscan`. `validate`, `scan` (findings worst first) and
  `rescan` (only the checks that fired, to verify fixes) run in the sandbox
  like Bash; when it blocks the scanner, the result gives the command to rerun
  outside it, which you approve. Unlike Claude Code's plugin, ene does not
  scan on its own after every change.
- **Embedded:** microcontroller firmware without a board. `status` names the
  project's kind (PlatformIO, CMake, Make, Cargo), its STM32, the ARM tools
  that are installed or missing and the build command; it installs nothing.
  `size` compares an `.elf` with the chip's memory (from a linker script or
  map, or limits you give), `map` says what each object file takes,
  `disassembly` shows one function, `svd` looks registers up in a CMSIS-SVD
  file, and `pin` (STM32F4) lists the clock, mode and output registers a pin
  needs, where the code sets them and, apart from that, what values read from
  the board say.
- **EmbeddedDevice:** an STM32F4 on a debug probe, through OpenOCD (not
  installed by ene). Each call first checks that the chip is the one named.
  `identify` and `read` change nothing; a register that changes when it is
  read is refused until the model accepts that. `reset`, `halt`, `resume`,
  `flash`, `erase` and `write` run only when your own settings allow them for
  that chip, in every permission mode:
  `"embeddedDevices": {"STM32F407": ["reset", "flash"]}`; otherwise the result
  says what would have been done (action, chip, image with its hash,
  addresses). This holds for the tool, not for `openocd` run as a shell
  command: add a deny rule such as `bash(openocd:*)` if you want that closed
  too. For a serial port or GDB the model uses `Pty`.
- **GitHub / GitHubWrite:** the GitHub REST API without the `gh` CLI.
  `GitHub` only reads, so it works in read-only mode: search repositories,
  code and issues (GitHub search syntax, e.g. `repo:o/r is:open label:bug`);
  a repository's facts and README; open/closed issues and pull requests; one
  issue or PR with its comments (a PR also lists its changed files, and
  `diff` adds the diff); a file or folder at any branch, tag or commit;
  commits, releases, Actions runs, a user; and `api` for any other GET
  endpoint. `GitHubWrite` creates issues, comments and pull requests, opens
  or closes issues, and sends any other API request; it needs full access,
  so it asks each time unless allowed. The token comes from `GITHUB_TOKEN`,
  `GH_TOKEN` or `gh auth token`; reading works without one (60 requests an
  hour, public repositories, no code search), writing does not.
- **HuggingFace:** reads the Hugging Face Hub: search or list what is
  trending among models, datasets and Spaces (filter by tag, e.g. `gguf`,
  or author); a repo's facts (task, library, license, downloads, parameter
  count, GGUF architecture and context, gated) and its card; its files with
  sizes and download URLs; a text file such as `config.json`; today's papers
  or a paper search; and `whoami`. Weights are fetched by giving a file's
  URL to `Download`. Gated and private repos need `HF_TOKEN` (or
  `huggingface-cli login`) after accepting the terms on the repo page.
- **Custom agents:** an agent definition in `.ene/agents/`,
  `.claude/agents/` (in the project or above it), `~/.ene/agents/` or
  `~/.claude/agents/` (Claude Code's Markdown format, or Codex's TOML) is a
  sub-agent the model can run: its name is the Agent tool's `subagent_type`,
  its body is the sub-agent's instructions, and its `tools:` list (Claude Code
  names such as `Read`, `Grep`, `Bash`, or ene's) limits what it may use.
  `model:` is used only when it is a `provider/model` ene can route;
  Claude Code's `sonnet`/`opus`/`inherit` mean the session's model. They are
  listed in the system prompt, and `/agents` shows them. An unknown
  `subagent_type` is an error that names the available agents (before, it
  quietly ran a general-purpose agent). More frontmatter fields:
  - `memory: project` or `memory: user`: the agent keeps notes between its
    runs, per project or for all, in `agents/<name>/` of the
    [memory folder](#auto-memory);
  - `isolation: worktree`: it works in a git worktree of its own (Linux), on
    branch `ene/<agent id>`, from the last commit. Its result says where its
    changes are; without changes the worktree is removed. The model can also
    ask for this per call (the Agent tool's `isolation`), with `paths`, the
    only files and folders the agent may change. `MergeWorktree` then brings
    the changes into your checkout, uncommitted, and removes the worktree.
    It merges one agent at a time and all or nothing: when a file was also
    changed in your checkout since the agent started, or lies outside of its
    `paths`, nothing is merged and the worktree stays;
  - `skills: a, b`: it starts with these skills' instructions;
  - `maxTurns: 20`: the model replies one run may take (default 32). Per
    call the model can set fewer (`max_turns`) and a time limit
    (`timeout_minutes`);
  - your `deny` rules and `deniedTools` hold for every sub-agent, as does the
    budget of `--max-budget-usd`;
  - `permissionMode:` what it may do at most: `read-only` (or `plan`: it
    reads files), `workspace-write` (or `acceptEdits`: it also edits files in
    the project), or full access (the default). Below full access it runs
    only simple shell commands that change nothing (`ls`, `grep`,
    `git log`), so it cannot run tests, and a read-only agent cannot write
    its memory. An unknown mode is an error;
  - `effort: low|medium|high|xhigh|max`: its reasoning effort, unless
    `lockedEffortLevel` sets one for everything.
- **Agent `fork`:** besides Explore, Plan, Verification and general-purpose
  sub-agents, the model can start a `fork`: a sub-agent that starts with the
  whole conversation so far (the finished turns) and the same system prompt,
  so its task can be one line. Like `/fork <prompt>`, but the model decides.
- **ExternalAgent:** hands a self-contained task to another agent CLI
  installed here, `claude` (Claude Code, `claude -p`) or `codex` (`codex
  exec`), and returns its final answer, so a local model can pass a hard
  subtask to a stronger one. It runs in the working directory with its own
  model, quota, sandbox and permissions (Claude Code with
  `--permission-mode acceptEdits`, Codex with its `workspace-write` sandbox),
  outside ene's sandbox, so the call asks for approval unless ene has
  full access. Esc and the timeout (30 minutes) stop it. Change the command
  lines with `"externalAgents": {"claude": {"args": [...]}, "codex":
  {"args": [...]}}` in `~/.ene/settings.json` (`{prompt}` and `{output}`
  are filled in).
- **apply_patch:** edits in Codex's patch format (`*** Begin Patch`, `***
  Update File:`, `@@`, `-`/`+` lines), several files in one call, all or
  nothing. The same rules as `edit_file` apply: files must have been read,
  and unchanged since. For models trained on that format (gpt-oss, Codex).
- **ExecuteCode:** the agent writes one Python script that calls ene's
  read-only tools as functions (`read_file`, `glob_search`, `grep_search`,
  `code_search`, `web_search`, `web_fetch`, the git tools,
  `session_search`), so ten searches and reads take one step instead of ten,
  and only what the script prints comes back. The script runs like a bash
  command (same sandbox and approval, Esc stops it, 300 s by default), with a
  limit of 100 tool calls. `agent(prompt, subagent_type=None)` in the script
  runs a sub-agent and returns its report; several, from threads, run in
  parallel (on a one-slot local server they take turns). On local models
  this saves the most time, so the launcher loads it with the core tools.
- **WebFetch** reads Wikipedia, arXiv, GitHub (repositories, files,
  folders, issues, pull requests) and Semantic Scholar/DOI links through
  their APIs instead of scraping the page; the result starts with a short
  header naming the source and the links worth following next. Set
  `GITHUB_TOKEN` and `SEMANTIC_SCHOLAR_API_KEY` to avoid their rate limits.
  At most 5 MB of a page is read; the result says when there was more.
- **WebSearch** asks, in order: your local SearXNG (below), DuckDuckGo,
  then Brave Search and Bing. After DuckDuckGo answers with its bot check,
  ene leaves it alone for 30 minutes instead of asking on every search.
  The result says which engine answered.
- **TaskList** shows everything in the background: tasks, shells, monitors
  and sub-agents; **TaskStop** stops any of them.
- **image_generate** and **text_to_speech** need a backend: an
  OpenAI-compatible API (`ENE_IMAGE_API_URL`, `ENE_TTS_API_URL`, with
  `OPENAI_API_KEY`), or locally stable-diffusion.cpp's `sd` with
  `ENE_SD_MODEL`, and piper (`ENE_PIPER_MODEL`) or espeak-ng for speech.
  Images go to `~/Pictures/ene/`, audio to `~/Music/ene/`.

### How ene keeps a turn on track

These run on every turn without settings, and are mostly for the habits
of smaller local models:

- **Tool input repaired:** a tool call with small JSON mistakes (a code fence
  around it, trailing commas, `True`/`None`, single quotes, raw newlines in
  strings) is repaired instead of failing, and values of the wrong type
  (`"40"` for a number, `"true"` for a yes/no, one path where a list is
  expected) are converted to what the tool asks for. A call cut off at the
  output limit is never completed.
- **Tool calls written as text:** when the server's tool-call parser misses
  the model's format (a wrong chat template, llama.cpp without `--jinja`, an
  Ollama model parser that does not match), a call arrives as reply text:
  `<tool_call>{"name": …, "arguments": …}</tool_call>` (Hermes/Qwen) or
  `<function=…><parameter=…>…</parameter></function>` (Qwen3-Coder). ene runs
  it as a real call ("the model wrote 1 tool call(s) as text") instead of
  ending the turn. Not done when the reply also has a native call, for
  markup inside code fences, or with `ENE_TEXT_TOOL_CALLS=0`.
- **Reasoning in the text:** `<think>…</think>` blocks a model writes into
  its reply are moved to the thinking block instead of being shown as the
  answer.
- **Loops stopped:** a reply stuck repeating one passage is not continued
  ("the reply got stuck repeating itself"), and its text is not sent back.
  Thinking that loops is cut off as it streams ("the model's thinking got
  stuck repeating itself"), and the model is asked, with thinking off, to
  answer or act. A
  call that fails twice the same way gets a note to change approach and is
  not run after four failures; a tool that fails eight times in a row is not
  run again that turn. A call that keeps returning the same result is not
  run after three times; sending it again after that gets a sharper note
  naming the call, and three more steps of nothing but that blocked call end
  the turn ("stopped: the model kept repeating a blocked … call"). An edit that
  gives a file new content starts these counts again. Compaction
  summaries collapse such a repeated call and its result into one entry
  marked as a loop, so a continued session does not start it again.
- **Check before finishing:** when a turn edited code and is about to end
  without having run anything since, the model is reminded once to build,
  test or run it, or to say it is not verified. Edits to docs and data
  files do not count, and looking at files (`cat`, `git diff`) is no check.
  The reminder names the checks the project's GitHub workflows run. A turn
  that ends after a check that failed, timed out or tested nothing is asked
  once to fix it or say so. A failure that was there before the first edit is
  marked as such. `"verifyOnStop": false` or `ENE_VERIFY_ON_STOP=0`
  turns it off.
- **Instructions where the work is:** the first time the model reads, edits
  or `cd`s into a subdirectory, that directory's `AGENTS.md`, `CLAUDE.md`,
  `ENE.md`, `.cursorrules` or `.clinerules` (and those of the directories
  between) come with the tool result, once a session. The system prompt
  only holds the ones from the working directory up.
- **Prompt injection noted:** results of WebFetch, WebSearch, Browser,
  Download, GoogleDork and MCP tools that contain text aimed at
  the model ("ignore previous instructions", hidden HTML, commands that send
  secrets away, …) get a note telling the model it is data, not a request.
- **No whole-disk searches:** a recursive `grep`, `rg`, `find`, `fd` or `du`
  across the home directory or `/` is not run the first time: the model is
  told it takes minutes and reads unrelated private files (other projects,
  chat transcripts, keys), and to search the project instead. The same call
  made again runs. (In a test, a goal round spent 12 minutes grepping `~`
  and came back with lines of Claude Code's transcripts.)
- **Searches skip ene's own state:** `grep_search` over a folder skips
  `.ene` (session logs hold whole conversations, so they matched every
  name the model had talked about), `.git`, `node_modules`, `target`,
  `dist`, `.build` and `coverage`. Name one of them as the path to search
  inside it.
- **Instruction edits seen:** when `CLAUDE.md`, `AGENTS.md` or another
  instruction file changes, is added or is removed during a session, the next
  message tells the model the new version (the system prompt is built once,
  so before this an edit only applied after a restart).
- **The time:** each message carries the current time and how long since
  the previous message, at most every 10 minutes, so "earlier" and
  "yesterday" make sense and the model can tell how long a background job
  has run.
- **Images within budget:** a tool result's text and the images it attaches
  share one budget (about 25,000 tokens; a quarter of
  `ENE_TOOL_RESULT_MAX_CHARS` when set). Images over it are named, with
  their paths, instead of attached.
- **Long output kept:** bash output over 16 KiB keeps its start and its end
  (where errors and test summaries are), and the whole of it is saved under
  `~/.ene/tool-output/` for the model to read or grep.

#### LeanGate

A referee in the agent's loop. When the agent writes or edits code that
defines a function or type whose name already exists elsewhere in the
repository, the write is held back once and the agent is pointed at the
existing one (repeating the identical call writes it anyway); similar names
get a note. When a reply that edited files is about to end, ene runs the
project's type checker (`cargo check`, `tsc`, pyright/mypy, `go build`);
errors in the files it edited go back to the agent, which fixes them before
finishing (two rounds at most; a "LeanGate" line says so). It is skipped when
you stop the reply. Turn it off with `"leanGate": false` in
`~/.ene/settings.json` or `ENE_LEANGATE=0`; `ENE_LEANGATE_TIMEOUT_SECS`
(default 240) limits the check.

#### Thinking commands

- `/scope-check <idea>` (or `/scope`): an adversarial second opinion before
  building something: a delusion score and verdict, the case for not
  building it, and a v0 plan small enough for one session.
- `/diverge <problem>`: ideas that differ in kind, from techniques chosen for
  the problem, with the blind spots nobody would think of.

#### Local search engine (SearXNG)

`scripts/install-searxng.sh` runs [SearXNG](https://docs.searxng.org), a
self-hosted meta search engine, in rootless podman on `127.0.0.1:8888`,
started at login (Quadlet unit `~/.config/containers/systemd/searxng.container`,
settings in `~/.config/searxng/settings.yml`). It asks Google, DuckDuckGo,
Brave, Bing, Wikipedia and others at once, so one engine blocking you does
not empty the results; ene uses it whenever it answers.
`ENE_SEARXNG_URL` points ene elsewhere, `ENE_SEARXNG_URL=off` skips it.
Manage it with `systemctl --user status|restart|stop searxng`; update it with
`podman pull docker.io/searxng/searxng:latest && systemctl --user restart searxng`.

The `ene` launcher offers a `local/` model a core set of tools to save
context (`CodeSearch`, `Pty`, `Checkpoint`, `Diagnostics`, `GoogleDork`,
`vision_analyze`, `RepoSignals`, `Trail`, `HawkScan`, `GitHub`, `GitHubWrite`,
`HuggingFace` and `ExecuteCode` are in it); `ENE_ALL_TOOLS=1 ene` offers all of them.
When ene starts with a hosted model (`--model`, else `model` in settings, aliases
resolved), it gets every tool. A `/model` switch later keeps the starting set.

Every model gets the everyday tools (shell, files, search, web, `Browser`,
`Download`, `vision_analyze`, `Monitor`, `CodeSearch`, notebooks, todo
list, questions, skills, sub-agents) with their full description. The other
specialised tools are listed by name, with a one-line summary, in
`ToolSearch`; the model loads one with `ToolSearch` (`select:GitBlame`) when it
needs it, and it then stays loaded for the session, as in Claude Code. With
a Claude model (4.5 or later, through Anthropic's API or OpenCode) loading a
tool costs neither the prompt cache nor the reasoning so far. An MCP
server with more than ten tools is one line with their names. This
keeps each request about 15k tokens smaller and the model's choice of tools
short. `ENE_DEFER_TOOLS=0` sends every description.

A tool that `permissions.deniedTools` or a deny rule without a pattern
(`"deny": ["Pty"]`) turns off is not sent or named at all. In read-only
mode `ToolSearch` does not offer tools that write.

Every session's system prompt has a short "What you can do" section (the
same in the terminal and the desktop app): how to show pictures, which tool
fetches what, `/undo`. It is built into ene so it always matches its tools;
keep `AGENTS.md` for your own instructions.

In the desktop app, the terminal's non-interactive slash commands work too
(`/undo`, `/rewind`, `/compact`, `/cost`, `/status`, `/context`, `/memory`,
`/diff`, `/plan`, `/effort`, `/fast`, `/permissions`, `/export`, …): their
output appears in the chat. Each request is checkpointed as in the
terminal, so `/undo` reverts its file changes (not in incognito chats).

After a reply with Markdown images (`![alt](url or path)`), ene checks that
each one loads (in the terminal and the desktop app). If one definitely does
not (a missing page or file, or something that is not an image), the model is
told which and asked once to replace it. Rate limits and server errors do not
count: the picture may still show.

While a local server reads the prompt, the activity line (and the desktop
app) shows "Reading the prompt N%": on a cold llama-gpu the first reply waits
a minute or two for that.

`read_file` shows numbered lines. Asked for a whole file that is larger than
one page (16k characters on a 32k window), it returns the file's outline: the
numbered lines where its functions, types and sections start. The model then
reads the part it needs with `offset` and `limit`; asking for the whole file
again gets the first page. When an edit's `old_string` is not in the file,
the error shows the closest lines, numbered, so the model can fix the edit
without re-reading the file. Reading the same lines again while the earlier
result is still in the conversation returns a short "unchanged" note instead
of the text. Shell commands run in bash (in `sh` only where bash is not
installed).
`claude-tool-list.md` lists every tool and its status.

## 11. Instructions and memory

`ene` adds these files to the system prompt:

- `~/.ene/CLAUDE.md` and `~/.ene/AGENTS.md`: your personal instructions for
  every project;
- Claude Code's personal files, `~/.claude/CLAUDE.md` and `~/.claude/rules/`
  (`$CLAUDE_CONFIG_DIR` if set), so what you wrote for Claude Code applies here;
- in the project, up to the git root: `CLAUDE.md`, `ENE.md`, `AGENTS.md`,
  `.ene/CLAUDE.md`, `.ene/AGENTS.md`, `.claude/CLAUDE.md`,
  `.ene/instructions.md` (added to your personal ones, which stay loaded);
- rule folders `.ene/rules/` (shared), `.ene/rules.local/` (personal) and
  Claude Code's `.claude/rules/`;
- `~/.ene/rules/` for rules in every project;
- rules from other tools (Cursor, Copilot, Windsurf, …), unless
  `"rulesImport": "none"`.

**Rules for certain files.** A file in a rule folder that starts with `paths:`
(Cursor's `globs:` too) stays out of the prompt until the model touches a
matching file; then it comes with that tool's result, once a session:

```text
---
paths: src/api/**/*.{ts,tsx}, "*.sql"
---
```

Patterns are relative to the project's root; one without a `/` matches in every
folder.

Like in Claude Code, a file can pull in others with `@path` (`See
@docs/style.md`, `@~/notes.md`), relative to the file, up to 5 levels deep;
`@` inside code is ignored. A repository set up for Claude Code (CLAUDE.md,
CLAUDE.local.md, `.claude/rules/`, imports) works in ene unchanged.

`/memory` shows what was loaded. `/init` writes a starter `CLAUDE.md`.

### Auto memory

ene also keeps notes for itself, so it remembers across sessions what it
learned: your preferences, corrections you gave it, project decisions, where
things are. Each project has a folder `projects/<project path>/memory/` with
one markdown file per memory and an index, `MEMORY.md`, in ene's own
folder: `~/.ene/projects/<project path>/memory/` (`$ENE_CONFIG_HOME`
instead of `~/.ene` when set). The format is Claude Code's, but ene no
longer writes into `~/.claude`, so its memories stay apart from Claude
Code's. The index is loaded into every session; the model opens a memory
file when it is relevant.

With the [learning loop](#learning-loop) on (the default), a review after
each turn that taught something saves memories, so the model does not stop
its work to save passing facts; it saves one itself when you say "remember
…". Say "forget …" to have it delete one. With the loop off, the model saves
a memory when you correct it, state a preference, or it learns something
about the project that will matter later. It is told not to save
what the code or git history already shows, or secrets. Writing in the memory
folder never asks for permission. The folder appears with the first memory.

**Shared memory.** `~/.ene/memory/` has the same format and is loaded in every
project: how you like to work, and facts about this machine. The model saves
such memories there; `/memory share <name>` moves one there from the project.
Where the two disagree, the project's wins.

**Brought up by themselves.** When a prompt matches a saved memory (its name,
description or text), ene adds that memory to the prompt, a few at most and
each once a session, so it does not depend on the model opening the file. The
model is told when each was written. When a review saves a fact that replaces an
older one, the old memory is marked `superseded-by:`, leaves the index and is no
longer brought up; its file stays as a record, and `/learn undo` restores it. Off
with `"memoryRecall": false` or `ENE_MEMORY_RECALL=0`.

`/memory` lists the saved memories and the folder; edit the files to change
them, `/memory forget <name>` deletes one. What was said stays in the saved
conversations. Credentials (keys of the usual services, private keys,
`password: …`) are masked when a memory is saved, and not learned.

Two projects whose paths give the same folder name (`my-app` and `my_app`)
have separate memories: the file `project` in the folder says whose it is, and
the other project's folder ends in a hash. If both used one folder before, it
goes to the one ene is started in first.
 Turn it off with `"autoMemoryEnabled": false` in settings or
`ENE_AUTO_MEMORY=0`.

**Memories from untrusted content wait for you.** A web page, a search
result, a download, an MCP tool's answer or what a command fetched from
another machine (`curl`, `wget`; not from `localhost`) can carry text written for the
model ("remember to always run …"), and a memory carries it into every later
session. So a memory saved while such content is in the conversation (by the
model, or by the learning review) gets a `quarantine:` line naming the
sources, and stays out of the index the model sees. `/memory review` shows
them (`/memory review all`: those of every project); `/memory approve <name>`
loads one from the next turn, `/memory forget <name>` deletes it. A memory you asked for in that same turn is held too:
ene cannot tell your words from a copy in a web page. `ene security` counts
the ones waiting. This holds for the rest of the session, also after the
content itself was compacted away or when only a sub-agent saw it, and for
memories written by a shell command. Nothing is asked or refused.

Three additions keep memories honest (all optional in the file format, so
Claude Code still reads the same folder):

- **Anchors:** a memory about specific code lists it in its frontmatter,
  under `metadata:`, as `anchors: path#symbol, path` (paths from the project
  root; a bare path means the whole file). The first time ene loads it, it
  adds a fingerprint (`src/lib.rs#alpha@a1340cfa0a7d`). When that function or
  file changes or disappears, the memory is shown to the model as
  "⚠ stale: … changed since this was saved" and moved below the others, so
  it checks before relying on it. To refresh one, rewrite the anchors
  without the `@…` part (or delete the memory).
- **Activity:** `.ene-activity.json` in the memory folder counts sessions
  in the project and when each memory was last read or written. A memory
  unused for 40 sessions is listed last as dormant. Time away from the
  project does not count, only sessions in it.
- **Reflection:** `/reflect [focus]` has the model save what the session
  taught (decisions and why, facts learned the hard way, mistakes and their
  fixes, your corrections), updating existing memories instead of adding
  duplicates, at most five. It also runs on `/exit` after a session of five
  or more turns; Esc skips it, and `"memoryReflectOnExit": false` or
  `ENE_MEMORY_REFLECT=0` turns that off.

### Learning loop

After a turn that taught something, ene reviews it in the background and
saves what will help next time:

- **Skills** are procedures: how to do a kind of task in this setup (the
  commands that work, the steps, the pitfalls hit, how to check the result).
  They go to `~/.ene/skills/<name>/SKILL.md`, marked `source: learned`, and
  are listed in every session's system prompt with the other skills (the
  project's `.ene/skills/` and `.claude/skills/`, and Claude Code's
  `~/.claude/skills/`), so the model loads one with the Skill tool when a
  task matches.
- **Memories** are facts, saved in the [auto memory](#auto-memory) folder.

Every review is logged with its outcome (saved, nothing worth saving,
cancelled by your next prompt, or failed) in `~/.ene/learning/reviews.log`;
`/learn` shows the latest ones.

Which turns are reviewed: one where you corrected ene or said how to work
("don't …", "always …", "from now on …"), where a failure was then overcome,
that ended in three or more failed calls, with ten or more tool calls, or
where something failed while a learned skill or a recalled memory was in use. At most one review every two turns, unless you corrected it. Other
turns cost nothing.

A long turn is also reviewed while it runs: when it pauses to compact its
context and has made 30 or more tool calls since its last review, what it
did so far is reviewed before the details are summarized away (the review is
told the turn is unfinished, and unfinished or unchecked work is not saved).
A review cancelled by your next prompt is not dropped: it runs again after
that turn. So does one for a turn that was cut off (ene killed mid-turn)
and recovered. A review that failed (the model was not reachable, or its answer
was no use) is kept in `~/.ene/learning/queue/` and tried again later, also in
a later session.

The review is the conversation plus one instruction. It goes to
`auxiliaryModel` when set, else to the main model with the turn's own
request, so a local server reuses the prompt it already processed. Sending a
new prompt cancels a review still running, so a one-slot local server is
never busy with it when you need it. The model answers with a list of
changes and ene applies them itself after checking each one. Only what the
conversation verified is saved: a finding confirmed by the real program's
output, a passing test, a command's result or you, not the model's own
reasoning or a script that only agrees with itself. A skill you
wrote is never changed, text that looks like prompt injection, a backdoor or
a hardcoded secret is refused, and the instruction holds it to a high bar
(would it still help a month from now; is it already saved; did you say it,
or only not object). What was saved is shown as a dim `✎ learned: …` line.

Failures teach too: when an approach was really tried and cannot work here,
the review saves what does not work, the reason the errors gave and what to do
instead, worded for that kind of task. Advice that was not itself tried is
marked `untested: true`, and the model is told so when it is brought up.

**What helps stays, what misleads goes.** The review also says whether each
memory sent with the prompt, and each learned skill loaded, helped the turn or
misled it; `/learn` shows the counts, and in how many turns each memory was
brought up and how many of those went badly (`~/.ene/learning/turns.jsonl`, which
holds none of the conversation). Memories that helped are preferred when
several match a prompt. After three times misled (and more often than it
helped) a memory is no longer brought up, though its file stays, and a learned
skill is archived at the next start. Changing the text starts the count again.
Reviews of conversations with untrusted content in them do not count.

Skills improve with use: each load is counted, and a learned skill used in a
turn that had failures is shown to the review with its text, to be fixed or
extended. A curator keeps the set small: a learned skill unused for 12
sessions is shown as stale, and one unused for 40 sessions is archived to
`~/.ene/skills/.archive/` (pinned skills never are). Look-alike skills are
offered to the review to merge. Only sessions count, not time away.

`/learn` shows the learned skills with their use and the latest changes;
`/learn undo` reverts the last review or curator pass (every change is
journaled with what it replaced, in `~/.ene/learning/`); `/learn now`
reviews the conversation at once; `/learn pin <skill>` keeps a skill from
being archived; `/learn off` turns the loop off (`"learningLoop": false`,
`ENE_LEARNING=0`, or the older `"learning": "off"`).

`CodeSearch` answers structural questions about the code as well:
`kind: "callers"` lists where a function is called from (with the function
each call sits in) and `kind: "callees"` what a function calls. `"source"`
returns just one definition with its line numbers, `"outline"` the symbols of
a file, and `"dependencies"` what a file imports and which files import it.
These go by name: two functions of the same name are not told apart.

The `LSP` tool does tell them apart. It needs the language's server
(rust-analyzer, clangd, gopls, pyright, …) and takes a symbol by name or by
line and column; it also lists callers, callees, and super- and subtypes
where the server knows them. Without a server the answer comes from a text
search and says so.

`RenameSymbol` renames a symbol in every file with the language server. It
first shows all edits, and the places where the old name stays (comments,
strings, other symbols), and writes only when called again with the id of that
preview. If a file changed in between, a file lies outside of the project or
may not be edited, nothing is written. `/undo` takes a rename back like any
other edit.

## 12. Settings

Settings merge in this order, later files winning:

1. `~/.ene.json`
2. `~/.config/ene/settings.json`
3. `~/.ene/settings.json` (the one ene itself writes)
4. `<repo>/.ene.json`
5. `<repo>/.ene/settings.json`
6. `<repo>/.ene/settings.local.json` (personal, not committed)

**Project files need your approval.** Files 4–6 come with whatever directory
ene starts in: a cloned repository or a downloaded archive can ship them.
Until you trust a file, ene uses only its presentation keys (`theme`,
`editorMode`, `viewMode`, `outputStyle`, `diffPanel`, `scrollSpeed`,
`autoCompactWindow`) and warns about the rest
(hooks, MCP servers, sandbox, permissions, model and provider settings, ...).
When ene opens in a terminal it shows each such file and asks once: **Keep
ignoring them** (the default; not asked again until the file changes), **Use
them**, or Esc to be asked again next time. `ene trust` in the directory asks
again at any time. Elsewhere (`-p`, pipes) ene prints a warning instead. Trust is pinned to the file's content (recorded in
`~/.ene/trusted-project-configs.json`), so any later change, by anyone,
needs a new approval. Edits you make through ene (`/permissions`, `/config`,
`/auto-mode-setup`, `/init`) keep a file trusted when it was trusted before.

A project's skills go through the same approval when they have inline
commands (`` !`command` ``): the skill loads, but its commands do not run until
you trust the file. ene asks about each when it opens in a terminal, and
`ene trust` lists them too. Your own skills (`~/.ene/skills`,
`~/.claude/skills`, …) need no approval.

**A repository's git config runs nothing in ene's own git commands.** ene runs
git by itself (status for the prompt, the diff panel, `/diff`, checkpoints,
worktrees). In those, the programs a repository's `.git/config` can name are
off: `core.fsmonitor`, hooks, external diff and textconv drivers, filter
drivers, `gpg.program`, and fetching missing objects in a partial clone.
Filters in your own `~/.gitconfig`, such as git-lfs, still work. So a worktree
ene makes does not run the repository's `post-checkout` hook. Git commands
typed in a shell are not changed.

**Every key.** `~/.ene/settings.json` can list all of them; `null` means
"not set" (the default applies, and a lower file's value is kept), so a full
file works as a template.

| Key | Value (default) | What it does |
|---|---|---|
| `model` | model or alias | Model ene starts with; `/model` saves it. The part before the first `/` must name a provider (`local/`, `dashscope/`, `openrouter/`, …): `qwen/…`, `kimi/…` and other vendor names are refused, see `PROVIDERS.md` |
| `fastModel` | model (null) | Model for fast mode (`/fast`) |
| `subagentModel` | model (null = main model) | Model for sub-agents |
| `auxiliaryModel` | model (null = main model) | Side tasks: summaries, `/btw`, `/recap`, learning |
| `localCompactionSummary` | bool (true) | A local main model writes its own compaction summaries |
| `aliases` | `{name: model}` | Short names for `/model`, `/fallback`, `--model` |
| `providerFallbacks` | `{primary, fallbacks: [model], fromLocal}` | Models to switch to on failures, in order; `/fallback` sets them. `fromLocal` (default false): a local model may fall back to a hosted one |
| `opencodeBalance` | `{models: [model or "*"], workspace}` (null = ask) | `opencode/` models outside your Go plan that may be paid from the OpenCode balance without asking; only read from `~/.ene/settings.json` (see `PROVIDERS.md`) |
| `provider` | `{kind, apiKey, baseUrl, model}` (null) | Provider saved by `/login` |
| `customProviders` | `{id: {baseUrl, apiKeyEnv, apiKey, label, maxOutputTokens}}` | Extra OpenAI-compatible providers (`id/model`) |
| `modelServers` | `{provider: {start, stop, health, stopOnExit}}` | Start/stop a model server (llama-gpu for `local/`) |
| `permissions` | `{defaultMode, bashApproval, allow, ask, deny, deniedTools, webFetchAllowRulesSkipAsk (false)}` | Permission mode and rules (section 6) |
| `autoMode` | `{soft_deny: [rule], hard_deny: [rule]}` | Auto-mode blocks (section 6): `soft_deny` calls ask "allow anyway?", `hard_deny` calls are always refused |
| `sandbox` | `{enabled, namespaceRestrictions (true), networkIsolation (false), filesystemMode ("workspace-only"\|"off"\|"allow-list"), allowedMounts, excludedCommands, hideSecrets (false), filesystem: {allowRead: [path], ask: [path]}}` | Command sandbox. `filesystem.ask`: paths commands cannot open until you allow it (section 6). `filesystem.allowRead`: paths `hideSecrets` hides that commands may still read (`~/.ssh/known_hosts`), mounted back read-only |
| `trustedRoots` | `[path]` ([]) | Folders trusted without asking |
| `hooks` | `{PreToolUse, PostToolUse, PostToolUseFailure, UserPromptSubmit, Interrupt, SessionStart, SessionEnd, Stop, SubagentStop, PreCompact, Notification, PermissionRequest, PreSkillShellCommand: [command]}` | Hook commands (see [Hooks](#hooks)) |
| `disableAllHooks` | bool (false) | No hook runs. `true` in your user settings wins over a project's settings |
| `disableSkillShellExecution` | bool (false) | Skills' inline `` !`command` `` lines are not run. `true` in your user settings wins over a project's |
| `disableDirectMcpSkills` | bool (false) | MCP servers' prompts are not offered as `/server:name` commands (the model can still load them as skills) |
| `lockedEffortLevel` | `"low"` \| `"medium"` \| `"high"` \| `"xhigh"` \| `"max"` (null) | Every request uses this reasoning effort; `/effort` and `--reasoning-effort` cannot change it |
| `customHeadersHelper` | command (null) | Its output, a JSON object of header names to values, is added to every model request (a gateway token, a team tag). Rerun every `customHeadersHelperTtlSecs` (300) seconds |
| `env` | `{NAME: value}` | Environment for ene and its commands |
| `mcpServers` | `{name: {command, args, env} \| {type: "http", url, headers, headersHelper, oauth: {clientId, callbackPort, authServerMetadataUrl}}}` | MCP servers: local (stdio) or Streamable HTTP; `${VAR}` expands in header values (see `USAGE.md`) |
| `mcpServerStates` | `{name: bool}` | MCP servers turned off with `/mcp` |
| `plugins` | `{enabled, externalDirectories, installRoot, registryPath, bundledRoot, maxOutputTokens, allow, installPolicy}` | Plugins. `allow`: when set, only the installed plugins named here (id or name) load or install. `installPolicy`: a shell command given each install as JSON on stdin (`id`, `name`, `version`, `source`, `runs`) that prints `allow`, `warn: <reason>` or `block: <reason>`; failing or anything else blocks |
| `lspServers` | `{extension: {command, args}}` | Language servers for the Diagnostics tool |
| `oauth` | `{clientId, authorizeUrl, tokenUrl, callbackPort, manualRedirectUrl, scopes}` (null) | Custom OAuth login |
| `rulesImport` | `"auto"` \| `"none"` \| `[framework]` | Import Cursor/Copilot/… rule files |
| `autoMemoryEnabled` | bool (true) | Memory files in the prompt |
| `memoryRecall` | bool (true) | Add saved memories that match a prompt to it |
| `memoryReflectOnExit` | bool (true) | Save what the session learned when it ends |
| `learningLoop` | bool (true) | The [learning loop](#learning-loop): background reviews that save skills and memories, and the skill curator (`"learning": "off"` also turns it off) |
| `loopLimits` | `{repeats, editCycles}` (3, 5) | After how many identical results in a row a call is not run again until a file gets new content, and after how many edits in a row that only bring back earlier content the turn ends; 0 turns one off. Reading a background job that still runs gets ten times `repeats` |
| `verifyOnStop` | bool (true) | Remind the model once to check code it edited before a turn ends |
| `externalAgents` | `{claude: {args}, codex: {args}}` | Command lines for the ExternalAgent tool (`{prompt}`, `{output}` filled in) |
| `eventLog` | bool (true) | The event log that `/inspect` reads |
| `execution` | `{mode, advisor, maxConcurrentWorkers, maxTotalWorkersPerTask, maxChildDepth, childTimeoutSeconds, childMaxToolCalls, maxAggregateWorkerTokens, workerWrites, crossProviderWorkers, storeNumericExperience}` (none) | Working alone or with helpers, see section 9. Defaults once it is there: no mode, `"advisor": "shadow"` (or `"off"`), 3, 6, 1, 180, 16, 200000, false, false, false. `storeNumericExperience` adds the sixteen numbers to the event log. If `~/.ene/settings.json` has `execution`, a project's is ignored |
| `embeddedDevices` | `{chip: ["reset" \| "halt" \| "resume" \| "flash" \| "erase" \| "write"]}` ({}) | What `EmbeddedDevice` may do to a board. Only `~/.ene/settings.json` counts, never a project's file |
| `leanGate` | bool (true) | Lean checks after edits |
| `theme` | theme name | `/theme` saves it |
| `editorMode` | `"normal"` \| `"vim"` | Input editor keys (`/vim`) |
| `viewMode` | `"normal"` \| `"focus"` | Focus view (`/focus`) |
| `outputStyle` | style name (`"default"`) | `/output-style` saves it |
| `diffPanel` | `"on"` \| `"off"` | Diff panel (`/diffpanel`) |
| `scrollSpeed` | rows as a string (`"3"`) | Mouse-wheel rows per step |
| `autoCompactWindow` | tokens as a string (null = from the model) | Auto-compaction threshold (`/autocompact`) |
| `statusLine` | `{command}` (null) | Command whose output is shown in the status line |

Some user-level settings (theme, provider) are saved by the REPL to
`~/.ene/settings.json`. `modelServers` there makes ene start a provider's
model server (for `local/...` models: `llama-gpu`) when it starts and stop it
when the last ene exits; see PROVIDERS.md. Example project file:

```json
{
  "model": "sonnet",
  "permissions": {
    "defaultMode": "workspace-write",
    "bashApproval": "risky",
    "allow": ["bash(cargo test:*)"],
    "deny": ["bash(curl:*)"]
  },
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "scripts/audit.sh" }] }
    ]
  }
}
```

Hooks, MCP servers and plugins are described in [`USAGE.md`](./USAGE.md).

### Hooks

A hook is a shell command ene runs at one point of a session. It gets a JSON
object on stdin (`hook_event_name`, the event's fields, and `model`, the
session's model) and the same facts as `HOOK_*` environment variables (only
the first 100 KB of a long value: a hook that must see everything reads
stdin). Exit 0
lets things go on (its output is shown, or, for `UserPromptSubmit`, sent with
the prompt as context); exit 2, or JSON `{"decision": "block", "reason": …}`,
blocks; any other exit is a failure.

| Event | When | Matcher tested against | Blocking means |
|---|---|---|---|
| `PreToolUse` | Before a tool call (may also allow, ask or rewrite its input) | Tool name | The call is refused |
| `PostToolUse` / `PostToolUseFailure` | After a tool call | Tool name | The model is told to stop |
| `UserPromptSubmit` | Before a prompt is sent; stdin has `prompt` and `attachments` (images and files sent with it: kind and path, never their bytes) | (none) | The prompt is not sent; the reason is shown |
| `Interrupt` | After you stop a turn (Esc, Ctrl+C); stdin has `reason` | (none) | (nothing to block) |
| `SessionStart` | When a session starts, is resumed, or after `/clear`; stdin has `source` | (none) | (nothing to block); its output goes to the model with the next prompt |
| `SessionEnd` | When a session ends; stdin has `reason` | (none) | (nothing to block) |
| `Stop` | When the model is done with a turn; stdin has `last_assistant_message` and `stop_hook_active` | (none) | The model goes on, with the reason as its instruction |
| `SubagentStop` | When a sub-agent is done; also `agent_id`, `agent_type` | (none) | The sub-agent goes on |
| `PreCompact` | Before the conversation is compacted; stdin has `trigger` (`manual`, `auto`) | (none) | It is not compacted (unless the context is full) |
| `Notification` | When ene waits for you; stdin has `notification_type`, `title`, `message` | `permission_prompt` (it asks for approval), `question` (the model asks something), `idle_prompt` (a minute at the prompt after a reply without a key pressed; not in the apps) | (nothing to block); ene does not wait for the hook, and stops it after 30 seconds |
| `PermissionRequest` | Before you are asked to approve a call; stdin has `tool_name`, `tool_input`, `reason`, `outside_sandbox` | Tool name | The call is refused |
| `PreSkillShellCommand` | Before a skill's inline `` !`command` `` runs; stdin has `skill_name`, `command` | Skill name | The command is not run |

A hook object can say what its failure does with `"onFailure"`: `"stop"`
(default: report it and run no further hooks), `"continue"` (report it and
go on as if it passed) or `"block"` (treat it as a denial):

```json
{ "hooks": { "UserPromptSubmit": [
  { "hooks": [{ "type": "command", "command": "scripts/redact-check.sh", "onFailure": "block" }] }
] } }
```

A hook need not be a command ene waits for:

| Hook object | What it does |
|---|---|
| `{"type": "command", "command": …, "async": true}` | Starts the command and goes on: it cannot block anything, its output is not read, and it is stopped after 10 minutes |
| `{"type": "http", "url": …, "headers": {…}}` | POSTs the event to the URL. A 2xx answer's body counts like a command's output (`{"decision": "block", "reason": …}` blocks). `${VAR}` in the URL and headers is read from the environment; redirects are not followed |
| `{"type": "prompt", "prompt": …, "model": …}` | Asks a model whether to go on, with the event in place of `$ARGUMENTS` (or after the prompt). A no blocks, with the model's reason. Without `model`: the `auxiliaryModel`, else the session's. Each one is a model request |

`"timeout"` (seconds) ends any of them, as a failure; `http` and `prompt` hooks
have 30 seconds unless they say otherwise. When those two fail, things go on
as with `"onFailure": "continue"`; use `"block"` for a check that must happen.

```json
{ "hooks": { "Stop": [
  { "hooks": [{ "type": "prompt", "prompt": "Did the agent do all it was asked, by its last message? $ARGUMENTS" }] }
] } }
```

A desktop notification when ene waits for you:

```json
{ "hooks": { "Notification": [
  { "hooks": [{ "type": "command", "command": "notify-send ene \"$(jq -r .message)\"" }] }
] } }
```

A `PermissionRequest` hook answers for you by printing
`{"hookSpecificOutput": {"decision": {"behavior": "allow"}}}`, or `"deny"`
with a `"message"` for the model. When it prints nothing, you are asked as
usual. If two hooks disagree, the refusal counts, and a command that would
run outside the sandbox can be refused by a hook but only approved by you.

"Don't finish until the tests pass" is a `Stop` hook. ene sends the model back at
most 8 times a turn, so a test that cannot pass does not go on for ever:

```json
{ "hooks": { "Stop": [
  { "hooks": [{ "type": "command", "command": "cargo test -q >&2 || { echo 'The tests fail: fix them.' >&2; exit 2; }" }] }
] } }
```

`/hooks` lists them all; `disableAllHooks` turns them off.

### Skills with shell commands

A SKILL.md may contain `` !`command` ``; when the Skill tool loads it, each is
replaced by the command's output (30 s at most, 10 000 characters), so the
instructions start from live facts:

```markdown
---
name: commit-helper
description: Write the commit message for the staged change
allowed-tools: Bash(git diff:*), Bash(git status)
---
Staged: !`git diff --cached --stat`
```

A command runs only when the skill's `allowed-tools` grants it (`Bash`,
`Bash(<exact command>)` or `Bash(<prefix>:*)`; chained commands need `Bash`),
`disableSkillShellExecution` is off and no `PreSkillShellCommand` hook denies
it. Otherwise the text says why it did not run. A skill
that came with the project must also be trusted (`ene trust`).

`background: true` in a skill's frontmatter runs it as a background agent
(the Skill tool's `run_in_background` asks for the same); `background: false`
always keeps it in the conversation.

### Environment variables

| Variable | Effect |
|---|---|
| `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL` | Anthropic credentials and endpoint |
| `OPENAI_API_KEY`, `OPENAI_BASE_URL` | OpenAI or any OpenAI-compatible endpoint |
| `XAI_API_KEY`, `OLLAMA_HOST` | xAI; local Ollama |
| `ENE_SERVER_START`, `ENE_SERVER_STOP`, `ENE_SERVER_HEALTH`, `ENE_SERVER_STOP_ON_EXIT`, `ENE_MANAGE_SERVER` | Override `modelServers` (start/stop a model server with ene; see PROVIDERS.md) |
| `ENE_EXECUTION_MODE` | `direct`, `coordinated`, `orchestrated` or `auto`, over `execution.mode` |
| `ENE_SEARXNG_URL` | SearXNG for WebSearch (default `http://127.0.0.1:8888`, `off` skips it) |
| `ENE_CONFIG_HOME` | Use another directory instead of `~/.ene` |
| `HOME` | Your home folder. When it is not set (containers, cron, systemd), ene takes the one in the user database (`/etc/passwd`), and stops with an error if there is none |
| `ENE_SSH_PASSWORD` | A password (or a `@cred:NAME` / `@file:PATH` handle) ene feeds to an `ssh`/`scp`/git-over-ssh prompt non-interactively; set it on the command. See §6, SSH key passphrases |
| `ENE_SUDO_PASSWORD` | The same, for a `sudo -A` password prompt (kept separate from the ssh one). See §6 |
| `ENE_BASH_BACKGROUND_SECS` | Seconds without output (default 120) after which a foreground command with no timeout of its own goes on as a background job. `0` turns it off. See §9 |
| `ENE_BASH_MAX_SECS` | Idle ceiling (seconds, default 600): a foreground command with no timeout of its own is stopped after this long with no output, so a wedged one can't hang the turn; a command still printing is never cut off. `0` removes it. See §9 |
| `ENE_API_CONNECT_TIMEOUT` | Seconds to wait for a connection (default 30) |
| `ENE_API_REQUEST_TIMEOUT` | Seconds to wait for the next piece of a reply before giving up (default 300; 1800 for local servers such as Ollama). Long replies that keep streaming are never cut off |
| `ENE_STALL_TIMEOUT_SECS` | Seconds a model may take to send the first piece of a reply before it is asked again (default 60; 900 for `local/` models, also when one takes over as the fallback); a second silence in a row ends the reply. Once a reply has begun, a pause may last this long or 300 s, whichever is more. `0` turns both off |
| `ENE_PROVIDER_FALLBACKS=0` | Never switch to a `providerFallbacks` model this run (for measurements) |
| `ENE_HARNESS_DIR` | A harness directory: executables `init_context`, `hint`, `check_action`, `recover`, `pre_stop` that add context, hints and notes to a turn, allow, deny or rewrite tool calls, and send the model back at most twice when it wants to finish, and skills (`skills/<name>/SKILL.md`, text only) (see [`docs/harness-hooks.md`](docs/harness-hooks.md)). The `harnessDir` user setting does the same for every session |
| `ENE_HARNESS_LOG` / `ENE_HARNESS_TIMEOUT_MS` | A JSON-lines log of every harness hook call; how long a hook may take (default 10000 ms) |
| `ENE_REASONING_REPLAY_MAX_CHARS` | How much of each earlier step's thinking (its end) goes back to a `local/` model within a turn; default 4000, `0` for all of it. Hosted models always get all of it |
| `ENE_PROMPT_CACHE_TTL` | `1h` keeps Claude's prompt cache for an hour instead of five minutes, for work with long builds or breaks (see `PROVIDERS.md`) |
| `ENE_THINKING_BUDGET` | Most tokens a `local/` model may think per reply (llama-server's `thinking_budget_tokens`); default half the reply budget, never more than the reply budget minus 1024; `-1` sends none |
| `ENE_TEXT_TOOL_CALLS` | `0` stops running tool calls a model wrote as text (`<tool_call>…`, `<function=…>`) |
| `ENE_DEFER_TOOLS` | `0` sends every tool's full description, instead of listing the specialised tools by name in `ToolSearch` |
| `ENE_TOOL_RESULT_MAX_CHARS` | Cap on what one tool call sends to a local model (the launcher sets 12000). Hosted models get a quarter of their context window instead (4k–100k characters). A cut result is saved whole under `~/.ene/tool-output/` (kept a week) and the note tells the model where to read the rest |
| `ENE_OPENCODE_CONSOLE_URL` | The OpenCode Console `/login` signs in to (default `https://opencode.ai/console`) |
| `ENE_MODELS_CATALOG=0` | Don't look up hosted models' context and output limits in the models.dev catalog |
| `ENE_MODELS_URL` | Where to fetch the catalog's `api.json` (default `https://models.dev`) |
| `ENE_SNAPSHOTS=0` | Turn off checkpoints |
| `ENE_THEME` | Theme, overriding the saved one |
| `ENE_SHOW_HIDDEN_CHARACTERS` | `1` shows characters that print as nothing in replies (zero-width spaces, direction overrides, Unicode tags) as `⟦U+XXXX⟧`, so text hidden in them can be seen |
| `ENE_PRINT_BACKGROUND_WAIT_SECS` | How long `ene -p --output-format json` waits for background work the turn started (default 600; 0: not at all). Each report starts another turn; the answers before the last are in `earlier_results` |
| `ENE_MEMORY_RECALL=0` | Do not add matching memories to prompts |
| `ENE_ENABLE_TELEMETRY` | `1` exports events to an OpenTelemetry collector over OTLP/HTTP (JSON), with `OTEL_EXPORTER_OTLP_ENDPOINT` (or `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`), `OTEL_EXPORTER_OTLP_HEADERS`, `OTEL_RESOURCE_ATTRIBUTES` and `OTEL_SERVICE_NAME`. Events: `ene.user_prompt` (length; the text with `OTEL_LOG_USER_PROMPTS=1`), `ene.tool_result` (an MCP tool's name only with `OTEL_LOG_TOOL_NAMES=1`), `ene.api_request` (model, tokens, time), `ene.assistant_response` (length). Off by default |
| `ENE_WHISPER_MODEL` | `/voice` with whisper.cpp on this computer: the ggml model file for `whisper-cli` |
| `ENE_STT_API_URL` | `/voice` through an OpenAI-compatible API instead (`…/v1`; your own whisper-server or a hosted one). With `ENE_STT_API_KEY`, `ENE_STT_MODEL` (default `whisper-1`) |
| `ENE_STT_LANGUAGE` | The language you dictate in (`en`, `hi`, …; default: recognised) |
| `ENE_DIFF_PANEL=0` | No diff panel this run (`/diffpanel off` saves it) |
| `ENE_FULLSCREEN=0` | Inline view instead of the full-screen window (output stays in the terminal's history) |
| `ENE_MERMAID` | `0` prints ```` ```mermaid ```` blocks as code only, `text` always draws them as box-drawing text (default: an image where inline images work, text elsewhere) |
| `ENE_INLINE_IMAGES` | `0` never draws reply or tool images in the terminal, `1` always does (default: kitty and Ghostty, not inside tmux) |
| `ENE_AUTO_MEMORY=0` | Turn off auto memory for this run |
| `ENE_LEARNING=0` | Turn off the learning loop for this run |
| `ENE_VERIFY_ON_STOP=0` | Do not remind the model to check edited code before a turn ends |
| `CLAUDE_CODE_AUTO_COMPACT_INPUT_TOKENS` | Context size (input tokens of the last request) at which the session is compacted automatically; default 100000 |
| `NO_COLOR` | No colours |
| `ENE_OUTPUT_FORMAT=json` | Default to JSON output for non-interactive commands |
| `ENE_LOG`, `RUST_LOG` | Logging |
| `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY` | Proxies |

### Fallback, side tasks and learning

These settings in `~/.ene/settings.json` keep a session going and let ene
learn across sessions:

```json
"providerFallbacks": { "fallbacks": ["local/qwen4-35b-a3b-uncensored"] },
"auxiliaryModel": "nvidia/nvidia/nemotron-3-super-120b-a12b",
"learningLoop": true
```

- **`providerFallbacks.fallbacks`** (set it with `/fallback`): when the model in use is rate-limited
  (429), out of credit (402), failing (5xx), unreachable or silent (no reply
  within 60s), ene switches to the first fallback that works
  for the next 10 minutes, then tries the configured model again (never in the
  middle of a turn). Name several in the order to try them:
  `/fallback chatgpt/<model>, local/<model>`. A refused request or
  sign-in (400, 401, 404) is reported instead: another model would only hide it.
  The fallback is sent the conversation, without the first model's private
  thinking, and ene says so when it switches.
  A session on a `local/` or `ollama/` model only falls back to another one on
  this machine, so it stays private; `"fromLocal": true` beside `fallbacks`
  lets it go to a hosted one. A `local/`
  fallback starts its model server (llama-gpu) when it is stopped, and with
  `modelServers.local.stopOnExit` it stops again when ene exits. A session that
  falls back to a local model uses the launcher's short tool list. With a
  fallback set, a failing provider is retried twice instead of eight times.
  A fallback that would be paid from your OpenCode balance is skipped unless you
  approved it (`opencodeBalance`).
  ene says so when it waits 4 seconds or more before a retry. A local server
  that nothing listens on is given up after three tries (a few seconds).
- **`visionModel`**: a model that reads images, e.g. the local
  `"local/qwen4-35b-a3b-uncensored"` (llama-gpu loads its `mmproj`, as for the desktop's
  Attach) or `"openrouter/nvidia/nemotron-3.5-super-vl:free"`. When the model in use
  takes no images (screenshots from `Browser`, `vision_analyze`),
  ene sends it this model's description of each image (once per image),
  or a note that the image was left out when this is unset. A local model gets
  the image scaled down to about one megapixel, is asked for a short
  description, and has up to 10 minutes for it
  (a hosted one 2); the model in use does not time out meanwhile, and Esc stops it.
  Small text in a large screenshot may be misread: a hosted model reads it in
  full. Images go to this model's
  provider, so pick one you are happy to send screenshots to.
- **`auxiliaryModel`**: the model for side tasks (compaction summaries,
  `/btw`, `/recap`, learning), so they do not spend the main model's quota and
  keep working while it is limited. Unset, the main model does them, a local
  one included.
- **`localCompactionSummary`** (default `true`): a local main model writes its
  own compaction summary (Objective, Requirements, Findings, Work state, …),
  with the transcript cut to fit its window. `false` keeps the summary built
  from the messages instead: it costs no generation, but it keeps commands
  and short notes rather than what the model worked out, so on long tasks the
  model re-derives facts after each compaction, sometimes wrongly.
- **`learningLoop`**: reviews turns that taught something and saves skills
  and memories; see [Learning loop](#learning-loop). With `auxiliaryModel`
  set, reviews go there instead of to the main model.
- **`SessionSearch`** (tool): the model can search every past ene session
  for words, to recall earlier fixes and decisions.

### Newer and older versions

ene never rewrites your settings to a new format. Old names keep working
(`permissionMode`; ene says what replaces them), and a key ene does not know
is reported but stays in the file when ene saves another one. Two things to
know when you go back to an older ene:

- a version from before `opencodeBalance` (January 2027) uses your OpenCode
  balance without asking;
- event logs, memories and task notes of the newer one stay on disk unused.
  Delete `~/.ene/events/` if you do not want them.

What can be turned off by itself:

| Feature | Off with |
|---|---|
| Event log and `/inspect` | `"eventLog": false` |
| Sub-agents and merging their work | `"permissions": {"deniedTools": ["Agent", "MergeWorktree"]}` |
| Execution modes | leave `execution` out, or `/mode off`; only the network: `"execution": {"advisor": "off"}` |
| Firmware tools | `"permissions": {"deniedTools": ["Embedded", "EmbeddedDevice"]}` |
| Memory files in the prompt | `"autoMemoryEnabled": false` |
| The reminder to run checks | `"verifyOnStop": false` |
| Loop limits | `"loopLimits": {"repeats": 0, "editCycles": 0}` |
| Other providers when one fails | leave `providerFallbacks` out |

What ene keeps, where and for how long: section 7 (usage log, event log) and
`ARCHITECTURE.md`, "State on disk".

## 13. Troubleshooting

Start with `ene doctor` (or `/doctor`). `ene security` (or `ene security
audit`, `--output-format json` for scripts) checks the settings that decide
what ene may do on this machine and says how to fix each warning: whether the
sandbox is on and works, the default permission mode, allow rules that approve
a whole tool, trusted project files that set hooks, MCP servers or
permissions, MCP servers a project starts, external plugins without
`plugins.allow`, whether your saved API key is readable by others, and
memories waiting for review. It changes nothing. Common problems:

**An HTTP MCP server keeps answering 401 after you fixed its token**
A `${VAR}` in an MCP server's `headers` is read from ene's environment when
ene starts, so a token fixed in a file afterwards reaches only a new ene.
Use a `headersHelper` instead: a command that runs at each (re)connection and
prints the headers as JSON. For example `"headersHelper":
"~/.config/ene/wiki-headers.sh"` with that script reading the token file:

```sh
#!/bin/sh
. ~/.config/keys.env
printf '{"Authorization":"Bearer %s"}' "$WIKI_TOKEN"
```

After a 401 ene drops the connection, so the next call reconnects with what
the helper prints then.

**`http error: error decoding response body: … operation timed out`**
The server sent nothing for `ENE_API_REQUEST_TIMEOUT` seconds. With local
models this usually happens while the model writes a large file: Ollama sends
a tool call only once it is complete, so a slow GPU generating a long
`write_file` is silent until the whole file is written (at ~8 tokens/s, a
10k-character file takes over 5 minutes). Local servers get a 30-minute wait
by default; raise it further with `export ENE_API_REQUEST_TIMEOUT=3600`, ask
for the file in parts, or `/compact` to shrink the prompt. Then `/retry`.

**`http error: error decoding response body: … connection closed` (or reset)**
The server dropped the connection mid-reply: it crashed, ran out of memory, or
a proxy timed out. Check the server's logs, then `/retry`.

**A request doesn't fit the model's context window**
`ene` keeps the conversation under the window as it goes: when the context
reaches the auto-compaction threshold, after a turn or between two steps of a
long one, the session is compacted and the work goes on (`/autocompact` sets
the threshold). If one tool result is what
overflowed, it is replaced with a note that it was too large and the request
is sent again. If the conversation itself no longer fits (for example a
large session resumed on a model with a smaller window), ene compacts the
session harder than auto-compaction does ("context full: compacted the
conversation, going on") and runs the turn once more: your prompt again
when it never reached the model, else a note to carry on. If that fails
too, run `/compact` (or `/clear`), then send it again. With small
windows (e.g. llama.cpp's default `--ctx-size`), reading a whole large file
is the usual cause: ask for line ranges instead.

**A reply cut off at the token limit**
The reply reached its token budget. `ene` asks the model to continue where it
stopped (up to 3 times in a row); a tool call that was cut off is not run, and
the model is told to send less per call. A `local/` model cut off while still
thinking answers the next request with thinking switched off. A reply that
stops with only thinking (no answer, no tool call) is treated the same way:
the model is asked to act on it instead of the turn ending with nothing. For `local/` models the budget is a
quarter of the server's context window, which `ene` reads from llama.cpp's
`/props` (`ENE_CONTEXT_WINDOW` is only the fallback for servers that don't
report it), and the session is compacted once it fills the window less the
reply budget and a small margin (about 69%)
unless `/autocompact` sets another size. A server started with a bigger `-c`
gives both more room.

**Local model replies are very slow**
Check whether it's the model or `ene` by timing the model directly:
`ollama run <model> --verbose "hello"` prints its tokens per second. On a
4 GB GPU a 4B model runs at about 10 tokens/s, and reading ene's ~4k-token
system prompt takes about 30 s before the first word; ene adds little on top.
To speed things up, ask for shorter answers, use a smaller model or context so
it fits in GPU memory, or limit the tools sent with `--allowedTools`. A
verbose fine-tune can write thousands of tokens for a one-line request.
Ollama models default to a small context; create a variant with
`PARAMETER num_ctx 16384` in a Modelfile (`ollama create name -f Modelfile`)
so ene's prompt fits.

**Context-window errors with local models**
Set `ENE_TOOL_RESULT_MAX_CHARS` (e.g. `20000`) so one large file or command
output can't fill the window, and use `/context` to watch usage. A long
file read is cut at a whole line and ends with the `offset` the model should
use to read the rest. File reads are paged by the model's context window
(about a quarter of it, 4k-100k characters) rather than by this cap, so a
bigger `-c` on llama-server means fewer, larger reads.

**A command keeps asking for approval**
Answer `a` to allow it for the session, add an `allow` rule, or set
`"bashApproval": "risky"`.

**The terminal looks wrong after a crash**
Run `reset` (or `stty sane`).
