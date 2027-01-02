# Implementation progress

Plan: [Ene-Agent-Plan.md](Ene-Agent-Plan.md). Baseline revision: `9b57b24` (2 January 2027).

| Task | Status |
|---|---|
| B01 | Done: tested against mocks, committed on `main` |
| E01 baseline | Done: `scripts/run-fixtures.py`, in CI |
| R01 | Done, on top of `providerFallbacks` |
| C01 | Done: `runtime/src/task_state.rs` |
| V01 | Done: `runtime/src/checks.rs` |
| L01 | Done, in `turn_guards.rs` and `ene-engine/src/guards.rs` |
| S01 | Done: `tools/src/{lsp_tool,code_search,rename_symbol}.rs` |
| T01 | Done: was present but for denied tools; `PermissionPolicy::refuses_every_call` |
| M01 | Done: was largely present; `runtime/src/{memory,memory_provenance,redact}.rs` |
| O01 | Done: `runtime/src/event_log.rs`, `ene-session/src/inspect.rs`, `/inspect` |
| W01 | Done: `tools/src/agent.rs`, `tools/src/local_tools.rs` (`MergeWorktree`) |
| H01 | Done without hardware: `tools/src/embedded/`; never run on a real board |

## B01 · Prevent ambiguous OpenCode billing

**Baseline.** Workspace tests: 2336 passed, 0 failed, 4 ignored. With only a test
seam added to the old routing, `a_failed_lookup_never_spends_the_balance` failed
on its first fixture (Console answers 503, model not in the catalog):
Go/balance inference calls were (0, 1), expected (0, 0). No live charge was observed.

**Change.** `api/src/providers/opencode_billing.rs` decides before each request;
all three protocols, streaming or not, take their URL from `approve`.
`ene-session/src/spending.rs` asks the user. Removed: `on_go`, `plan_pays`, the
global last list.

**Decisions**

- An approval is for one message (all its model calls), until ene exits, or always
  (`opencodeBalance`). One approval per HTTP request would stop an agent at every step.
- When the lookup fails, a model the catalog lists in the Go plan is still tried on
  the Go API, as before. This rests on the documented behaviour that Go never charges
  the balance. An expired answer may serve Go in the same way, never the balance.
- `opencodeBalance` is read from the user's settings only, not a project's.
- A lookup that got no connection may use the configured fallback. A missing
  approval, an unavailable model or an unreadable answer may not.
- A fallback that needs an unapproved balance is skipped.

**Verification** (from `rust/`; `--workspace` was run as four parallel groups)

| Check | Result |
|---|---|
| `cargo test --workspace --locked` | 2356 passed, 0 failed, 4 ignored |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | clean |
| `scripts/fmt.sh --check`, docs check, `git diff --check` | clean |
| `python3 -m unittest discover -s tests` | 131 passed |

Not checked: the live OpenCode service, the question on a real screen (only its
answer parsing is tested), and HawkScan (no `HAWK_API_KEY`).

**Release.** New optional setting `opencodeBalance`; no migration. Behaviour
change: unattended runs on balance-only models (Opus, Sonnet) stop until it is set.
Rollback: revert the patch, which also brings back the silent balance route.

## E01 · Baseline

**Before.** `evals/` with `scripts/run-evals.py` measures real models;
`mock_parity_scenarios.json` covers the Anthropic wire format (12 scenarios).
Nothing tested provider handoff, broken streams or repeated calls with the binary.

**Change.** `scripts/run-fixtures.py` runs the built `ene` in a disposable home and
project against scripted OpenAI-compatible providers, twice each, and compares the
two runs. An unscripted request, a second write or a wrong exit code fails.
Recorded: requests per provider, calls, failed and repeated calls, compactions,
tokens, time, time to the first call. `run-evals.py` now also records failed and
repeated calls and cached tokens; what a run did not report stays null.

**Baseline at `7a80077`** (11 fixtures): 6 passed. The other five were findings:

| Fixture | What ene did | Task |
|---|---|---|
| no-fallback-on-bad-request | sent the conversation to the fallback after a 400 whose text had "connection" in it | R01 |
| no-fallback-on-auth | the same after a 401 | R01 |
| local-stays-local | sent a local session to a hosted fallback | R01 |
| garbage-stream | gave up on one garbled reply | R01 |
| repeated-failure | never blocked an identical failing command | L01 |

Live quality was not measured (it would spend the OpenCode Go limits).

## R01 · Provider continuity

**Decisions**

- Listing a model in `providerFallbacks` is the approval to send it the
  conversation; ene names the destination when it switches. No extra question.
- Whether another model can help is judged by the kind of error, not by words in it.
- A session on a local model stays on this machine unless `fromLocal` is true.
- Thinking goes back only to the provider it came from.
- The configured model is tried again after 10 minutes, but never mid-turn.
- "Offline" is not detected separately: each candidate that cannot be reached is
  passed over once, which ends at the local model if it is in the list.
- No new turn record format: tool calls keep their IDs in the session as it is.

**Verification.** 13 of 13 fixtures (quota, chain, smaller window, cut stream after a
write, no network, no local server, bad request, auth, local session). Rust tests
2356 passed; 1 timing test
(`an_attached_monitor_stops_watching_at_timeout…`) failed once under full load and
passed 6 of 6 alone. Clippy, format and docs clean; Python 133 passed.
Not checked: live providers.

**Release.** New optional `providerFallbacks.fromLocal`. Behaviour changes: auth and
malformed-request errors are reported instead of switching, and local sessions no
longer fall back to hosted models by default. Rollback: revert.

## L01 · Loops

**Found.** The guard against identical results never fired for a plain repeated
command: ene's own "same result as your previous N call(s)" note made each result
look new. Where it did fire, it also blocked a test rerun after an edit when the
test failed the same way.

**Change.** Marked repeats and changed run times ("in 0.53s") count as the same
result. An edit that gives a file new content resets the counts. Edits that only
bring back earlier content are counted: note at 2 (change approach) and 3 (new plan
from the failed attempts), turn ended at 5. Reading a job that still runs has ten
times the patience. Limits in `loopLimits`, 0 = off.

**Decisions.** File changes made by shell commands are not seen, so they do not reset
the counts. Denied calls were already never retried by ene (`write-denied`). Retry
budgets are not shared between client and engine: the client's retries are final
for the engine already (`RetriesExhausted` is fatal there).

## V01 · Evidence of checks

**Change.** Each test, build and lint run in a shell is recorded: command, folder,
status (passed, failed, skipped, blocked, timed out, unclear), exit code, seconds,
failures by name, end of the output, number of edits before it. An edit makes it
stale. `cargo test | tail` is judged by its output, as its exit code is `tail`'s.
Failures that were there before the first edit are told apart. Headless JSON has
`verification` and `checks`. The reminder before a turn ends now also comes after a
check that did not pass, names the checks in the project's GitHub workflows, and is
no longer skipped because of a `cat` or `git diff`.

**Decisions.** ene does not run checks by itself: the model does, with the usual
permissions. No separate revision hash: staleness comes from ene's own edits, so
edits made outside of ene are not noticed. Checks run as background jobs are not
recorded.

**Verification (L01 and V01).** 2362 Rust tests passed, 0 failed, 3 ignored, plus doc
tests; clippy, format, docs clean; 133 Python tests; 19 of 19 fixtures, each twice.

**Release.** New optional `loopLimits`. At most one more model request in a turn that
edited code and ended on a failed check; `verifyOnStop: false` turns it off.

## C01 · Task state through compaction

**Present before.** Compaction before the window is full, by the tokens the provider
counted (tool definitions included) against the model's window less the reply; atomic
checkpoint of a running turn; full outputs on disk; repeated reads of unchanged lines
answered with a note; no compaction on a network error (only a refused request that
says the window is full counts).

**Missing, now built.** A versioned record of the task taken from the messages, not
written by a model: see ARCHITECTURE.md, "Context-window recovery".

**Decisions.** It is in the session file, not a file of its own, so both are replaced
in one atomic write. Constraints are not picked out: every message of the user is kept
(up to 8000 characters, the first and newest whole), which loses nothing to a wrong
guess. Files changed by shell commands are not in the list of changes.

**Verification.** `compaction-keeps-the-task`: the summarizing model answers with
nothing useful, two compactions and a restart follow, and the model still gets the
constraint, the finished steps, the failed one and the file someone else changed, and
finds the dropped messages in the transcript. Unit tests for a damaged and a newer
record. 2366 Rust tests, 133 Python tests, 20 of 20 fixtures.

**Measurement.** Up to about 2000 tokens more after a compaction.

**Release.** Sessions of older versions open as before; an older ene ignores
`task_state`. Rollback: revert.

## S01 · Symbols

**Present before.** `LSP` (definitions, references, calls, symbols, diagnostics by
position) and `CodeSearch` (text index of symbols, callers, callees).

**Missing, now built.** `CodeSearch` kinds `source` (one definition, with its lines and
the revision of its file), `outline` and `dependencies`. `LSP` by symbol name, super-
and subtypes, a wait until rust-analyzer has loaded the project (before that it
answered with parts), a mark when a list was cut, and a text search labelled as one
when no server is there. `RenameSymbol`: preview, then apply by the preview's id.

| Asked for | Where |
|---|---|
| find_symbol, find_references, get_callers, get_callees | `LSP`; `CodeSearch` by text |
| get_type_hierarchy | `LSP` supertypes, subtypes (rust-analyzer has none: `goToImplementation`) |
| get_file_outline, get_dependency_graph, read_function | `CodeSearch` outline, dependencies, source |
| rename_symbol | `RenameSymbol` |

**Decisions.** No Tree-sitter and no SQLite: the existing index answers outlines, and
neither latency nor a wrong outline called for a new dependency. Outlines and
dependencies go by text and say so; dependencies are of one file, not a whole graph.

**Verification.** With rust-analyzer: two functions `go` in two modules, one renamed,
its call in a third file follows, the other stays, and callers are right afterwards.
With clangd: preview, leftovers, a changed file changes the id, a file outside of the
folder is refused. Both skip where the server is missing, so CI does not run them.
2371 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 20 of 20 fixtures.

**Measurement** (characters / 4). One function against its whole file: 554 to 20706,
1448 to 17907, 546 to 14504 tokens.

**Release.** No setting. Rollback: revert.

## T01 · Tools on demand

**Present before.** About twenty everyday tools in full, the others by name in
`ToolSearch` until loaded; with Claude, loading keeps the prompt cache; a fallback
model gets the tools the conversation has used; `ENE_DEFER_TOOLS=0` sends everything;
only `--allowedTools` are found.

**Missing, now built.** A tool that a deny rule turns off was named, found and "loaded",
then refused. It is not sent or named any more. In read-only mode `ToolSearch` does not
load tools that write.

**Decision.** The list sent does not change with the mode: that would cost the prompt
cache, and Claude's signed thinking, at each change into and out of plan mode.

**Verification.** Fixtures `tool-loaded-late`, `denied-tool-stays-hidden`,
`read-only-hides-writers`; every fixture now also compares the order of the tools
between its two runs. Before the change, the denied tool's fixture failed.
2372 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 23 of 23 fixtures.

**Measurement** (characters / 4). Tool definitions of a request: 6770 tokens, against
18530 with every tool in full.

**Release.** No setting. Rollback: revert.

## M01 · Memory

**Present before.** Memories as files per project and shared, with date, source, state
of the code they are about (a changed file marks them stale), what replaced them and
how often they helped; brought up by the words of the prompt, as background and not
as instructions; those written after untrusted content wait for the user; learned
texts are checked for injected instructions; `/memory`, `/learn`, switches to turn
each off; `SessionSearch`, for one folder or all.

**Missing, now built.**
- Projects whose paths differ only in a special character (`my-app`, `my_app`) shared
  one folder. Each now has its own.
- Credentials are masked in memories when they are saved and when they are brought up,
  and refused in learned skills and memories.
- `/memory forget` deletes any memory, not only held ones, with the copies that
  `/learn undo` would bring back.

**Found on the way.** A memory written by a `~/…` path after untrusted content was not
held for review, because the path was not expanded. Fixed.

**Decisions.** No SQLite index: recall reads the few files themselves, so a deleted
memory is gone at once and there is no index to clear. Learning stays on by default as
before (the plan has it opt-in): `"learningLoop": false` turns it off. Masking goes by
shape, so a password written out in a sentence is not recognized. Forgetting a memory
leaves the saved conversation it came from.

**Verification.** Fixtures `memory-after-restart` and `memory-from-a-page-is-held`;
unit tests for folders, masking, learning and forgetting. 2376 Rust tests passed,
0 failed, 3 ignored; 133 Python tests; 25 of 25 fixtures.

**Release.** A folder used by two projects goes to the one ene is started in first;
the other starts empty. Rollback: revert; an older ene ignores the `project` file.

## O01 · What a session did

**Present before.** `/usage`, `/cost`, `/stats` (speed of each request), `/context` (what
fills the window), the usage log, the headless report's `checks`, export to an
OpenTelemetry collector.

**Missing, now built.** Retries, switches with their reason, failed calls and checks were
shown once and then gone. Each session now has an event log, and `/inspect` adds it up;
`/inspect timeline` lists it.

**Decisions.** The log holds names, figures, paths of edited files, check commands and
error lines, not the conversation. Cost is worked out from the tokens when asked, not
stored. Quota left is called unknown: ene has no figure for it. Replay means reading
the events: nothing is run again.

**Verification.** A known trace adds up (tokens per model over two runs, one request
without a count is called that and not 0). Fixture `events-add-up`: counts by kind, and
neither a synthetic password in the prompt, a key in the provider's error nor the edit
itself is in the log. Size limit, pruning, torn line and odd ids in unit tests.
2379 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 26 of 26 fixtures.
Not tried on a real screen.

**Release.** `"eventLog": false` or `ENE_EVENT_LOG=0` turns it off. At most 1 MB for a
session and 100 sessions; deleted with the session. Rollback: revert, delete
`~/.ene/events`.

## W01 · Workers

**Present before.** Sub-agents in worktrees of their own, a limit on how many run at
once, a cap on model replies, stop and resume, one budget shared with the parent
(`--max-budget-usd`), approval before the OpenCode balance is used, permission modes.

**Missing, now built.** `MergeWorktree`; `paths`, `timeout_minutes` and `max_turns` for
one agent. A merge counts as an edit, so the reminder to run the checks follows it.

**Found on the way.** The user's `deny` rules and `deniedTools` did not hold for
sub-agents: their permissions were built without any rules. Fixed. `ask` rules still do
not apply to them, as nobody is there to answer.

**Decisions.** `paths` is enforced at the merge, not at each edit: a shell command could
get around a check of the file tools. Overlaps are found by comparing files with the
commit the agent started at, which also covers edits by the user and earlier merges,
so `branch_lock.rs` (declared modules) is not used. Overlapping edits are refused, not
merged line by line. No token limit for one agent, only replies, time and the shared
budget. Merging works for agents of the running session.

**Verification.** Two agents with separate files merge beside the user's uncommitted
edit, which stays; an overlap, a moved checkout, a stray file and a file that may not be
edited are each refused with nothing written. Fixtures: `agent-worktree-is-merged`,
`agent-that-stalls-is-stopped` (1.2 s limit), `agent-keeps-the-deny-rules`.
2380 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 29 of 29 fixtures.

**Release.** Nothing changes unless an agent is given these options, except the deny
rules. Rollback: revert.

## H01 · Embedded tools

**Present before.** Shell, `Pty` (serial ports, GDB) and language servers; nothing that
knows an image, a linker map or a register.

**Built.** `Embedded` (read-only, needs no board): project, chip and toolchain; size
against the chip's memory; linker map; disassembly of one function; CMSIS-SVD lookup;
what a GPIO pin needs. `EmbeddedDevice` (OpenOCD, which covers ST-Link): identify, read
registers, and the actions that change a board.

**Decisions.** The ELF, map and SVD readers are written here; the one new direct
dependency besides `sha2` is `quick-xml`, and both were already in the lock file.
`EmbeddedDevice` changes a board only if `embeddedDevices` in the user's own settings
names chip and action; it returns what it would have done instead of waiting for an
answer, so unattended work goes on. A register whose reading has a side effect, or that
no SVD describes, is refused until the model accepts it. Values from a board are always
labelled `measured`, findings in the source `in_code`.

**Not built.** No adapter of its own for serial and GDB/MI (`Pty` does both, without the
device permission), no build action (`status` gives the command for the shell). `openocd`
typed as a shell command is not covered by `embeddedDevices`; MANUAL.md says how to deny
it. Building a PlatformIO or ARM GCC project was not tried: neither is installed here.

**Verification.** A sample STM32F407 image (built with clang, its source beside it), a
map in GNU ld's format and a small SVD, both written by hand. Tests: over-budget image,
every cut of the image file, clock of GPIOA off, another chip than named (looked at, not
touched), not allowed (no connection made), side effects of reads. OpenOCD is a stand-in
script. Lookups in the vendor's RP2040 SVD were right for three registers. Fixture:
`firmware-without-a-board`.
2391 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 33 of 33 fixtures.

**To validate on a real board** (not done): with OpenOCD and an ST-Link, `identify` with
the right and a wrong `target`; `read` of `RCC.AHB1ENR` and `GPIOA.MODER` against GDB;
then, with `"embeddedDevices": {"STM32F407": ["flash", "reset"]}`, flash a known image.

**Release.** Both tools load on demand; `permissions.deniedTools` removes them. Rollback:
revert.

## E01 · Comparison with the baseline

`scripts/run-fixtures.py --baseline evals/results/fixtures-baseline-7a80077.json`, each
fixture twice, scripted replies, so nothing here says how well a real model does.

| | `7a80077` | Now |
|---|---|---|
| The 11 baseline fixtures | 6 passed | 11 passed |
| All fixtures | | 33 of 33 |
| Requests to a fallback that must not get them (`no-fallback-*`, `local-stays-local`) | 3 | 0 |
| Garbled reply | gave up | asked again once (1.3 s) |
| Identical failing command | never blocked | blocked |
| Tool definitions sent with the first request | | about 7,000 tokens (27,825 characters); all tools would be about 18,500 |
| Time of a run, release build, median of 7: `write-denied` / `edit-and-check` | 0.04 s / 0.07 s (the build of 2 January, 02:49, before the plan) | 0.04 s / 0.07 s |

**Found by the comparison.** Debug builds had become 0.17 s slower per run. The cause was
the pattern that masks credentials, used for the event log: it repeated Unicode `\w` and so
was slow to compile. Now ASCII classes. The slower release build was not measured.

**Not measured.** Live quality: task success, tokens and cost with a real model before and
after. It would spend the OpenCode Go limits and needs the user's approval.

## Release checklist

| Item | Evidence |
|---|---|
| B01 on its own, mock transport, provider docs | `7a80077`, PROVIDERS.md |
| E01, R01: baseline, provider order under faults | `handoff-*`, `offline-*`, `no-fallback-*` |
| C01, V01, L01: restart in a failing multi-file task, no write repeated | `restart-mid-task` (two edits and two checks in all), `compaction-keeps-the-task` |
| S01, T01, M01: scoped retrieval, context saved | `tool-loaded-late`, tool definitions above, `memory-*`. Context saved by S01 was not measured against whole-file reads |
| O01, W01, H01 off together | `minimal-config`: no event written, none of the four tools offered or loadable, the edit and its check work |
| Old settings, aliases, unknown settings | `old-settings-still-work`; `a_change_keeps_settings_ene_does_not_know` |
| Precedence, retention, rollback, troubleshooting | MANUAL.md section 12 ("Newer and older versions") and 13; ARCHITECTURE.md, "State on disk" |
| Storage migrations | none that remove anything |
| Features reversible one by one | the table in MANUAL.md section 12; one commit for each task |
| Formatting, tests, lint, diff | 2391 Rust tests passed, 0 failed, 3 ignored; 133 Python tests; 33 of 33 fixtures; clippy, format, docs check and `git diff --check` clean |

**Still open**

- Live providers (OpenCode Go, ChatGPT Plus, local Qwen) were not contacted for any task.
- `EmbeddedDevice` has never talked to a board; `/inspect` and the balance question were
  not tried on a real screen.
- HawkScan did not run: no `HAWK_API_KEY`.
- `openocd` and other programs typed as shell commands are outside of `embeddedDevices`.
