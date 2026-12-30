# Harness hooks

ene's turn has five points where a *harness*, rather than the model, can
steer it. Each is an optional executable in one directory, so a candidate
harness is just a directory: an optimizer (or you) can write one, run the
task suite with it (`scripts/run-evals.py --harness DIR`), and keep it only
if more tasks pass. Nothing has to be rebuilt.

This is step 2 of the harness-optimization plan in `TODO.md`; step 1 is the
task suite in `evals/`, and `scripts/optimize-harness.py` has a model write
and test candidate harnesses automatically (`evals/README.md`). Parts to
build one from are in `evals/harness/library/`.

## Turning it on

| Setting | Meaning |
|---|---|
| `ENE_HARNESS_DIR` | the harness directory (wins over the setting) |
| `harnessDir` in `~/.ene/settings.json` | the same, for every session (user settings only: a project's `.ene.json` can't set it, so a cloned repo can't run code through it) |
| `ENE_HARNESS_TIMEOUT_MS` | how long a hook may take (default 10000) |
| `ENE_HARNESS_LOG` | a JSON-lines file recording every call: `stage`, `input`, `answer`, `error`, `ms`; a loaded skill is stage `skill` with its name in `input` |

Sub-agents (`Agent`) run with the same harness.

## The five stages

Each hook gets one JSON object on stdin, with `stage` and `cwd` plus the
fields below, and prints one JSON object (or nothing, meaning "no opinion").

| Executable | Runs | Gets | May answer |
|---|---|---|---|
| `init_context` | once per turn, before the first request | `prompt` | `{"context": text}`: sent with the prompt as `[harness context]` |
| `hint` | before every model request (sub-agents and child threads too) | `thread`, `request` (number in the turn), `last_calls` (`[{name, input}]`), `last_results` (`[{output, is_error}]`) | `{"hint": text}`: added to that request as `[harness hint]` |
| `check_action` | before each tool call is authorized | `thread`, `tool`, `input` | `{"decision": "allow"}`, `{"decision": "deny", "reason": text}`, or `{"decision": "rewrite", "input": {...}}` |
| `recover` | after each tool call returns | `thread`, `tool`, `input`, `output` (first 16k chars), `is_error` | `{"note": text}`: appended to the result as `[harness] text` |
| `pre_stop` | when the model is done with the turn (not in sub-agents) | `last_message` (first 16k chars), `holds` (0 or 1: how often this turn was held) | `{"decision": "hold", "reason": text}`: the model goes on, with the reason as its instruction |

Context and hints reach the model for that turn or request only; they are
not saved in the session, so a harness can't grow the conversation. Texts
over 8000 characters are cut.

A rewritten call goes through the PreToolUse hooks again, as they judged the
original; their answer to the rewritten call is the one that counts, and an
input they change is not shown to `check_action` a second time. It is then
authorized like any other (permission mode, approvals), so a harness can't
widen what ene may do. A denied call reaches the model as an error result
("the harness refused this call: …").

`pre_stop` can hold a turn twice; after that ene does not ask it again. It has
its say after your own `Stop` hooks, in the same rounds (8 at most, theirs
included). A held turn is still the same turn: `init_context` does not run
again. A `hold` without a reason is ignored.

## Skills

A harness may also hold skills, `skills/<name>/SKILL.md`:

```markdown
---
name: retest
description: Use after changing code, before the final answer.
---
Run the smallest test that covers the change, then the whole suite. ...
```

The model sees every skill's name and the first 160 characters of its
description, and loads the text with the Skill tool when it decides to, so the
description has to say when. A harness skill goes before a skill of the same
name in the project or the user's own folders. It is text only: ene never runs
inline shell commands (`` !`...` ``) in it. The optimizer rejects a candidate
with such a command, with any frontmatter but `name` and `description` (no
`allowed-tools`), or with other files under `skills/`.

## Running untrusted harnesses

A harness is code. `scripts/run-evals.py --harness DIR` therefore runs ene
(and with it every hook) under bubblewrap by default: read-only filesystem,
a throwaway overlay over `~/.ene`, a private `/tmp`, and only the task's
scratch directory writable (see `evals/README.md`). Setting
`ENE_HARNESS_DIR` for your own sessions runs the hooks unconfined, with
ene's own permissions; use it only for harnesses you have read.

## Failure is cheap

A hook that exits non-zero, times out, or prints something other than a
JSON object is skipped with a dim warning, and the turn goes on as if it
weren't there. A broken candidate harness loses task success; it never
breaks a turn.

## Example

`evals/harness/example/` has one of each (Python, stdlib only): a file map
as context, a hint after a run of failed calls, a veto on `git push` and
history rewrites plus a path for path-less greps, and a note after a failing
test run.

```sh
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored          # baseline
scripts/run-evals.py --model local/qwen4-35b-a3b-uncensored \
    --harness evals/harness/example --baseline evals/results/<baseline>.json
```

The results file records the harness and, per run, how often each hook ran
(`harness_calls`).

## Where it lives

`rust/crates/ene-engine/src/harness.rs` (the protocol); `tools.rs`
(`ToolHost::run`: `check_action` after PreToolUse hooks and before the
permission check, `recover` after PostToolUse hooks and the turn guards);
`provider.rs` (`EnePrompt::invoke_model`: `hint`); `engine.rs`
(`init_context`, added to the turn like an attachment);
`ene-session/src/session_hooks.rs` (`Chat::stop_hook`: `pre_stop`).
